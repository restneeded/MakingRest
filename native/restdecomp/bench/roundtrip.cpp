// Runs functions of an image and their recompiled C on the same memory and compares what they did.
// Usage: roundtrip IMAGE FIRST TRIALS. The table of functions comes from roundtrip.py.
// The image is mapped without its imports: every import is a stub, so nothing gets out.
#include "roundtrip.h"
#undef min
#undef max
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
#include <vector>
#include <map>
#include <set>

struct Test { u64 rva; void* made; char result; const char* args; };
extern const Test tests[];
extern const int test_count;
extern const std::set<u64> narrow;    // slots of imports that return 32 bits
u64 image_base;

static const u64 BUF = 0x10000, BUFS = 4, OBJ = 0x100, STUBS = 0x4000;
static u8 *mem, *tls, *thunks;       // objects, thread storage, stubs
static u64 *vtable;
static DWORD_PTR stack_low, stack_high;
static std::map<u64, std::vector<u8>> dirty;     // page -> its first content
static std::vector<std::pair<u64, u64>> writable; // of the image
static CONTEXT back;
static volatile long running, serial;
static volatile int fault; static volatile u64 fault_at, fault_to;
static std::vector<u64> calls; static u64 seed; static u32 returned;
static HANDLE self; static bool is_narrow[0x4000];     // by stub
static u64 junk, *junk_at; static u8 *enter, *resume;   // what registers and the stack hold that nobody set
static u8 *gates, *gate; static std::map<u64, u64> gate_of;
u64 through(u64 f) {
    u64& to = gate_of[f];
    if (!to) {
        to = (u64)gate;
        u8 code[] = {0x48, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0, 0x48, 0x8B, 0, 0xFF, 0x25, 0, 0, 0, 0};    // mov rax, junk_at; mov rax, [rax]; jmp [f]
        memcpy(code + 2, &junk_at, (size_t)8); memcpy(gate, code, sizeof code); memcpy(gate + sizeof code, &f, (size_t)8);
        gate += 32;
    }
    return to;
}

static u64 mix(u64 x) { x += 0x9E3779B97F4A7C15; x = (x ^ x >> 30) * 0xBF58476D1CE4E5B9; x = (x ^ x >> 27) * 0x94D049BB133111EB; return x ^ x >> 31; }
static u64 object(u64 r) { return (u64)mem + r % (BUF * BUFS / OBJ - 8) * OBJ; }
static u64 pointers = 70;             // of 100 values
static u64 any(u64 r) {
    u64 v = mix(r), k = r >> 32 & 0xFFFF;
    if (k % 100 < pointers) return object(v);
    k = 35 + r % 65;
    if (k < 60) return (v & 15) | (v >> 8 & 15) << 32;
    if (k < 75) { f32 f[2] = {(f32)(i32)(v & 255) / 8, (f32)(i32)(v >> 8 & 255) / -4}; return bits<u64>(bits<f64>(*(u64*)f)); }
    if (k < 90) return 0;
    if (k < 95) return bits<u64>((f64)(i64)(v & 1023) / 16);
    return v;
}
static void fill(u8* p, u64 n, u64 s) {
    for (u64 k = 0; k < n; k += 8) *(u64*)(p + k) = k % OBJ == 0 ? (u64)vtable : any(mix(s + k));
}
extern "C" u64 stub(u64 a, u64 which) { calls.push_back(which); returned++; u64 r = any(mix(seed * 31 + returned)); return is_narrow[(u32)which % STUBS] ? (u32)r : r; }

static bool in_image(u64 a) { for (auto& w : writable) if (a >= w.first && a < w.second) return true; return false; }
static const int SPARES = 48;
static u64 spares[SPARES]; static int spare_count;
// Goes on where the fault was, without what its handling left on the stack.
static LONG go_on(EXCEPTION_POINTERS* e, u64 to) { junk_at[5] = to; e->ContextRecord->Rip = (u64)resume; return EXCEPTION_CONTINUE_EXECUTION; }
static LONG CALLBACK on_fault(EXCEPTION_POINTERS* e) {
    if (!running || GetCurrentThreadId() != GetThreadId(self)) return EXCEPTION_CONTINUE_SEARCH;
    auto r = e->ExceptionRecord;
    u64 to = r->NumberParameters > 1 ? r->ExceptionInformation[1] : 0;
    if (r->ExceptionCode == EXCEPTION_ACCESS_VIOLATION && r->ExceptionInformation[0] == 1 && in_image(to)) {
        for (u64 page = to & ~0xFFFull; page <= to + 15; page += 0x1000) {
            if (dirty.count(page) || !in_image(page)) continue;
            dirty[page].assign((u8*)page, (u8*)page + 0x1000);
            DWORD old; VirtualProtect((void*)page, 0x1000, PAGE_READWRITE, &old);
        }
        return go_on(e, e->ContextRecord->Rip);
    }
    bool access = r->ExceptionCode == EXCEPTION_ACCESS_VIOLATION;
    if (access && (r->ExceptionInformation[0] == 8 || e->ContextRecord->Rip == to) && !in_image(to) && to - (u64)thunks > STUBS * 32) {
        // A call of something that is no function is one more thing that is called.
        return go_on(e, (u64)thunks + (STUBS - 512 + mix(to) % 512) * 32);
    }
    if (access && to >= 0x10000 && to < 0x7FF000000000 && spare_count < SPARES) {
        // Memory comes as it is asked for.
        MEMORY_BASIC_INFORMATION info; u64 at = to & ~0xFFFFull;
        if (VirtualQuery((void*)to, &info, sizeof info) && info.State == MEM_FREE && VirtualAlloc((void*)at, 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)) {
            fill((u8*)at, 0x10000, at); spares[spare_count++] = at;
            return go_on(e, e->ContextRecord->Rip);
        }
    }
    fault = r->ExceptionCode == EXCEPTION_STACK_OVERFLOW ? 3 : 1; fault_at = (u64)r->ExceptionAddress; fault_to = to;
    running = 0;
    *e->ContextRecord = back;
    return EXCEPTION_CONTINUE_EXECUTION;
}
static volatile int patience = 8;     // Turns of 20 ms. Our C is compiled without optimization and gets more.
static DWORD WINAPI watch(void*) {
    long last = -1; int same = 0;
    for (;;) {
        Sleep(20);
        if (!running) { last = -1; same = 0; continue; }
        if (serial != last) { last = serial; same = 0; continue; }
        if (++same < patience) continue;
        SuspendThread(self);
        if (running && serial == last) { CONTEXT c; c.ContextFlags = CONTEXT_CONTROL; GetThreadContext(self, &c); fault = 2; fault_at = c.Rip; running = 0; SetThreadContext(self, &back); }
        ResumeThread(self);
    }
}

typedef u64 (*Whole)(...); typedef __m128 (*Xmm)(...);
struct Outcome { int fault; u64 at, to; u64 rax; v128 xmm; std::vector<u8> mem; std::map<u64, std::vector<u8>> pages, spare; std::vector<u64> calls; };

__declspec(noinline) static void run(void* f, bool wide, const u64* a, Outcome& o) {
    static u64 slots[64]; for (auto& s : slots) s = (u64)tls;
    static f64 d[16]; static u64 rax; static __m128 xmm; static void* fn; static bool is_wide; static u64 old_tls;
    memcpy(d, a, sizeof d); fn = f; is_wide = wide; rax = 0; xmm = _mm_setzero_ps();
    fault = 0; calls.clear(); returned = 0; serial++;
    old_tls = __readgsqword(0x58);
    static volatile int stage; stage = 0;
    RtlCaptureContext(&back);
    if (stage == 0) {
        stage = 1;
        __writegsqword(0x58, (u64)slots);
        u64 room = 0x8000 + (junk & 0xF0) * 16; u64* low = (u64*)_alloca(room);
        for (u64 k = 0; k < room / 8; k++) low[k] = junk;
        junk_at[0] = junk; junk_at[1] = (u64)fn; fn = enter;
        running = 1;
        // Through `...` the first four go in both kinds of registers.
        if (is_wide) xmm = ((Xmm)fn)(d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7], d[8], d[9], d[10], d[11], d[12], d[13], d[14], d[15]);
        else rax = ((Whole)fn)(d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7], d[8], d[9], d[10], d[11], d[12], d[13], d[14], d[15]);
        running = 0;
    }
    __writegsqword(0x58, old_tls);
    if (fault == 3) _resetstkoflw();
    o.fault = fault; o.at = fault_at; o.to = fault_to; o.rax = rax; o.xmm = xmm; o.calls = calls;
    o.mem.assign(mem, mem + BUF * BUFS);
    while (spare_count) { u64 at = spares[--spare_count]; o.spare[at].assign((u8*)at, (u8*)at + 0x10000); VirtualFree((void*)at, 0, MEM_RELEASE); }
    for (auto& p : dirty) {
        o.pages[p.first].assign((u8*)p.first, (u8*)p.first + 0x1000);
        memcpy((void*)p.first, &p.second[0], (size_t)0x1000);
        DWORD old; VirtualProtect((void*)p.first, 0x1000, PAGE_READONLY, &old);
    }
    dirty.clear();
}

static bool on_stack(u64 x) { return x >= stack_low && x < stack_high; }
static bool in_us(u64 a);
static bool same_text(u64 x, u64 y);
// The return address of a call from here tells nothing. Without the bytes in which `x` and `z` differ, as those came from leftovers.
static u64 known(u64 x, u64 z) { u64 d = x ^ z, m = 0; for (int k = 0; k < 64; k += 8) if (!(d >> k & 255)) m |= 255ull << k; return m; }
static bool same(const u8* a, const u8* b, const u8* c, u64 n, u64& at) {
    for (u64 k = 0; k < n; k += 8) {
        u64 x = *(u64*)(a + k), y = *(u64*)(b + k);
        if (x != y && (x ^ y) & known(x, *(u64*)(c + k)) && !(on_stack(x) && on_stack(y)) && !in_us(y) && !same_text(x, y)) { at = k; return false; }
    }
    return true;
}
static bool in_us(u64 a) { static u64 us = (u64)GetModuleHandleA(0); return a >= us && a < us + 0x4000000; }
// Two copies of one string.
static bool same_text(u64 x, u64 y) {
    if (x - image_base > 0x40000000 || y - image_base > 0x40000000) return false;
    __try { return (strlen((char*)x) > 1 && !strcmp((char*)x, (char*)y)) || (wcslen((wchar_t*)x) > 1 && !wcscmp((wchar_t*)x, (wchar_t*)y)); }
    __except (EXCEPTION_EXECUTE_HANDLER) { return false; }
}
static u64 rel(u64 a) { return a >= image_base && a < image_base + 0x40000000 ? a - image_base : a; }

int main(int argc, char** argv) {
    HMODULE h = LoadLibraryExA(argv[1], 0, DONT_RESOLVE_DLL_REFERENCES);
    if (!h) { printf("load %lu\n", GetLastError()); return 2; }
    image_base = (u64)h;
    int first = atoi(argv[2]), trials = atoi(argv[3]);
    GetCurrentThreadStackLimits(&stack_low, &stack_high);
    DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(), &self, 0, FALSE, DUPLICATE_SAME_ACCESS);
    // Fixed places, so that a run can be repeated.
    mem = (u8*)VirtualAlloc((void*)0x200000000, BUF * BUFS, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    tls = (u8*)VirtualAlloc((void*)0x210000000, BUF, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    gate = gates = (u8*)VirtualAlloc(0, 0x400000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
    vtable = (u64*)VirtualAlloc((void*)0x220000000, 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    thunks = (u8*)VirtualAlloc((void*)0x230000000, STUBS * 32 + 0x2000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
    for (u64 k = 0; k < STUBS; k++) {
        u8* t = thunks + k * 32;
        t[0] = 0xBA; *(u32*)(t + 1) = (u32)k;                    // mov edx, k
        t[5] = 0xE9; *(i32*)(t + 6) = (i32)((STUBS - k) * 32 - 10); // jmp shared
    }
    {
        u8* t = thunks + STUBS * 32; u64 s = (u64)stub; junk_at = (u64*)(t + 0x1000);
        auto put = [&](std::initializer_list<int> b) { for (int x : b) *t++ = (u8)x; };
        auto load = [&](int rex, int reg) { put({rex, 0x8B, 0x05 | reg << 3}); *(i32*)t = (i32)((u8*)junk_at - t - 4); t += 4; };
        auto keep = [&](int reg, int slot, bool back) { put({0x48, back ? 0x8B : 0x89, 0x05 | reg << 3}); *(i32*)t = (i32)((u8*)(junk_at + slot) - t - 4); t += 4; };
        // Fills the stack below, and keeps every register.
        auto flood = [&](u32 n) {
            keep(0, 2, false); keep(1, 3, false); keep(7, 4, false);
            u32 words = n / 8; i32 low = -(i32)n;
            put({0xB9}); memcpy(t, &words, (size_t)4); t += 4; put({0x48, 0x8D, 0xBC, 0x24}); memcpy(t, &low, (size_t)4); t += 4;    // mov ecx, words; lea rdi, [rsp - n]
            load(0x48, 0); put({0xF3, 0x48, 0xAB});                                                         // rep stosq
            keep(0, 2, true); keep(1, 3, true); keep(7, 4, true);
        };
        auto trash = [&] {
            load(0x48, 1); load(0x48, 2); load(0x4C, 0); load(0x4C, 1); load(0x4C, 2); load(0x4C, 3);
            for (int x = 1; x < 6; x++) put({0x66, 0x48, 0x0F, 0x6E, 0xC1 | x << 3});     // movq xmm, rcx
        };
        put({0x48, 0x83, 0xEC, 0x28, 0x48, 0xB8}); memcpy(t, &s, 8); t += 8; put({0xFF, 0xD0}); // sub rsp, 0x28; mov rax, stub; call rax
        flood(0x4000); trash(); put({0x66, 0x48, 0x0F, 0x6E, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0xC3});     // movq xmm0, rax; add rsp, 0x28; ret
        resume = t;
        flood(0x4000); put({0xFF, 0x25}); *(i32*)t = (i32)((u8*)(junk_at + 5) - t - 4); t += 4;
        enter = t;
        flood(0x8000);
        load(0x48, 0);
        for (int x = 8; x <= 0x20; x += 8) put({0x48, 0x89, 0x44, 0x24, x});                     // the places of the four arguments
        load(0x4C, 2); load(0x4C, 3); put({0xFF, 0x25}); *(i32*)t = (i32)((u8*)(junk_at + 1) - t - 4);     // rax, r10, r11; jmp [target]
        // What an image writes over the stubs must not stay for the next run.
        DWORD was; VirtualProtect(thunks, STUBS * 32 + 0x1000, PAGE_EXECUTE_READ, &was);
    }

    auto nt = (IMAGE_NT_HEADERS64*)(image_base + ((IMAGE_DOS_HEADER*)h)->e_lfanew);
    auto dir = nt->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT];
    u64 stubs = 0; DWORD old;
    if (dir.Size) for (auto d = (IMAGE_IMPORT_DESCRIPTOR*)(image_base + dir.VirtualAddress); d->FirstThunk; d++) {
        for (u64* s = (u64*)(image_base + d->FirstThunk); *s; s++) {
            VirtualProtect(s, 8, PAGE_READWRITE, &old);
            if (narrow.count((u64)s - image_base)) is_narrow[stubs % (STUBS - 512)] = true;
            *s = (u64)thunks + stubs++ % (STUBS - 512) * 32;
        }
    }
    auto sec = IMAGE_FIRST_SECTION(nt);
    for (int k = 0; k < nt->FileHeader.NumberOfSections; k++) {
        if (sec[k].Characteristics & IMAGE_SCN_MEM_EXECUTE) {
            // `int 0x29` ends the process before any handler runs, so it becomes `ud2`. It comes after
            // `mov ecx, reason` or a jump around it.
            u8* c = (u8*)image_base + sec[k].VirtualAddress; u64 n = sec[k].Misc.VirtualSize;
            for (u64 at = 0; at + 7 <= n; at++) if (c[at + 5] == 0xCD && c[at + 6] == 0x29 && ((c[at] == 0xB9 && !c[at + 2] && !c[at + 3] && !c[at + 4]) || (c[at + 3] == 0x8B && c[at + 4] >> 3 == 0x19) || (c[at + 3] >> 4 == 7 && c[at + 4] == 2))) {
                VirtualProtect(c + at + 5, 2, PAGE_EXECUTE_READWRITE, &old); c[at + 5] = 0x0F; c[at + 6] = 0x0B; VirtualProtect(c + at + 5, 2, old, &old);
            }
        }
        if (!(sec[k].Characteristics & IMAGE_SCN_MEM_WRITE)) continue;
        u64 a = image_base + sec[k].VirtualAddress, n = (sec[k].Misc.VirtualSize + 0xFFFull) & ~0xFFFull;
        VirtualProtect((void*)a, n, PAGE_READWRITE, &old);
        // Pointers that nothing has set yet would end most runs.
        for (u64 p = 0; p + 8 <= n && p + 8 <= sec[k].SizeOfRawData; p += 8) if (!*(u64*)(a + p) && mix(p) & 1) *(u64*)(a + p) = any(mix(a - image_base + p));
        for (u64 p = (sec[k].SizeOfRawData + 7) & ~7ull; p + 8 <= n; p += 8) *(u64*)(a + p) = any(mix(a - image_base + p));
        VirtualProtect((void*)a, n, PAGE_READONLY, &old);
        writable.push_back({a, a + n});
    }
    AddVectoredExceptionHandler(1, on_fault);
    CreateThread(0, 0, watch, 0, 0, 0);
    ULONG spare = 0x4000; SetThreadStackGuarantee(&spare);

    for (int n = first; n < test_count; n++) {
        const Test& t = tests[n];
        printf("%llx start\n", t.rva); fflush(stdout);
        int good = 0, faults = 0, loose = 0, endless = 0; bool bad = false; Outcome last{};
        // Each run that does not end costs time, and tells no more than the one before.
        for (int k = 0; k < trials && !bad && endless < 3; k++) {
            seed = mix(t.rva * 1000 + k);
            pointers = k % 4 == 0 ? 35 : k % 4 == 1 ? 97 : k % 4 == 2 ? 85 : 65;
            u64 a[16];
            for (int i = 0; i < 16; i++) {
                u64 r = mix(seed + i), v = mix(r);
                char kind = i < (int)strlen(t.args) ? t.args[i] : '?';
                if (kind == 'p') a[i] = r % 8 ? object(v) : r % 16 ? v & 7 : 0;
                else if (kind == 'f') a[i] = (v & 0xFFFFFFFF00000000) | bits<u32>((f32)(i32)(v & 1023) / 16 - 20);
                else if (kind == 'd') a[i] = bits<u64>((f64)(i64)(v & 1023) / 16 - 20);
                else if (kind == 'i') a[i] = (v & 0xFFFFFFFF00000000) | (r % 4 ? v & 15 : (u32)v);
                else a[i] = v;
            }
            Outcome x, y, z, w;
            for (int pass = 0; pass < 4; pass++) {
                printf("%llx pass %d of trial %d\n", t.rva, pass, k); fflush(stdout);
                junk = pass & 1 ? ~0x5EED0BAD7BAD0BE0 : 0x5EED0BAD7BAD0BE0;
                for (u64 k = 0; k < 512; k++) vtable[k] = (u64)thunks + (STUBS - 512 + k) * 32;
                fill(mem, BUF * BUFS, seed); fill(tls, BUF, seed + 1);
                patience = pass >= 2 ? 100 : 8;
                run(pass >= 2 ? t.made : (void*)(image_base + t.rva), t.result == 'x' || t.result == 'f' || t.result == 'd', a, pass == 0 ? x : pass == 1 ? z : pass == 2 ? y : w);
            }
            u64 at = 0;
            if (x.fault == 2) endless++;
            if (x.fault) { last.fault = x.fault; last.at = x.at; last.to = x.to; }
            // What depends on such leftovers says nothing, nor does memory that is not aligned: the
            // compiler reads it all the same.
            if (!!x.fault != !!z.fault || x.calls != z.calls || (x.fault && !y.fault && x.to == ~0ull)) { loose++; continue; }
            if (x.fault || y.fault) {
                if (!!x.fault != !!y.fault) { printf("%llx bad trial %d fault %d at %llx to %llx, ours %d at %llx to %llx\n", t.rva, k, x.fault, rel(x.at), x.to, y.fault, rel(y.at), y.to); bad = true; }
                else faults++;
                continue;
            }
            u64 r = x.rax, s = y.rax, r1 = 0, s1 = 0; char c = t.result;
            u64 mask = c == '1' ? 0xFF : c == '2' ? 0xFFFF : c == '4' ? 0xFFFFFFFF : c == '8' ? ~0ull : 0;
            if (c == 'f' || c == 'd' || c == 'x') { r = low_u64(x.xmm); s = low_u64(y.xmm); mask = c == 'f' ? 0xFFFFFFFF : ~0ull; if (c == 'x') { r1 = high64(x.xmm); s1 = high64(y.xmm); } }
            // A callee that returns nothing leaves what was there.
            if (c == 'f' || c == 'd') mask &= known(low_u64(x.xmm), low_u64(z.xmm)) & known(low_u64(y.xmm), low_u64(w.xmm));
            if (mask && c <= '8') mask &= known(x.rax, z.rax) & known(y.rax, w.rax);
            if (c == 'x') { mask = known(r, low_u64(z.xmm)); u64 high = known(r1, high64(z.xmm)); r1 &= high; s1 &= high; }
            if (((r ^ s) & mask || r1 != s1) && !(on_stack(r) && on_stack(s))) { printf("%llx bad trial %d result %llx (%llx, %llx), ours %llx, calls %zu, ours %zu\n", t.rva, k, r & mask, r, c <= '8' ? z.rax : low_u64(z.xmm), s & mask, x.calls.size(), y.calls.size()); bad = true; continue; }
            if (x.calls != y.calls) { printf("%llx bad trial %d calls %zu, ours %zu\n", t.rva, k, x.calls.size(), y.calls.size()); bad = true; continue; }
            if (!same(&x.mem[0], &y.mem[0], &z.mem[0], BUF * BUFS, at)) { printf("%llx bad trial %d memory at %llx: %llx, ours %llx\n", t.rva, k, at, *(u64*)&x.mem[at], *(u64*)&y.mem[at]); bad = true; continue; }
            for (auto* o : {&x, &y}) for (auto& p : o->pages) {
                auto &px = x.pages, &py = y.pages;
                const u8* one = px.count(p.first) ? &px[p.first][0] : (u8*)p.first; const u8* two = py.count(p.first) ? &py[p.first][0] : (u8*)p.first; const u8* three = z.pages.count(p.first) ? &z.pages[p.first][0] : (u8*)p.first;
                if (!bad && !same(one, two, three, 0x1000, at)) { printf("%llx bad trial %d data_%llx: %llx, ours %llx\n", t.rva, k, rel(p.first) + at, *(u64*)(one + at), *(u64*)(two + at)); bad = true; }
            }
            std::vector<u8> plain(0x10000);
            for (auto* o : {&x, &y}) for (auto& p : o->spare) {
                fill(&plain[0], 0x10000, p.first);
                const u8* one = x.spare.count(p.first) ? &x.spare[p.first][0] : &plain[0]; const u8* two = y.spare.count(p.first) ? &y.spare[p.first][0] : &plain[0]; const u8* three = z.spare.count(p.first) ? &z.spare[p.first][0] : &plain[0];
                if (!bad && !same(one, two, three, 0x10000, at)) { printf("%llx bad trial %d memory at %llx: %llx, ours %llx\n", t.rva, k, p.first + at, *(u64*)(one + at), *(u64*)(two + at)); bad = true; }
            }
            if (!bad) good++;
        }
        if (!bad) printf("%llx ok %d faults %d loose %d, last fault %d at %llx to %llx\n", t.rva, good, faults, loose, last.fault, rel(last.at), last.to);
        fflush(stdout);
    }
    puts("done"); fflush(stdout);
    TerminateProcess(GetCurrentProcess(), 0);
}
