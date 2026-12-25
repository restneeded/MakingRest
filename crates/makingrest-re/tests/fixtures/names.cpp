// A program for the live naming tests, linked to the runtime DLLs and stripped, so what is not
// virtual can only be recognised by what it does. There is no RTTI at all unless it is built
// with CLASSES: even `new` would bring in the exception classes of the runtime.
#include <process.h>
#include <stdio.h>
#include <stdlib.h>
#include <windows.h>
#define NOINLINE __declspec(noinline)
#define EXPORT extern "C" __declspec(dllexport)

volatile long g_ticks;
volatile unsigned char g_mode;

// --- Callbacks: the API says what each is ---

DWORD WINAPI Worker(void *context) {
    for (int i = 0; i < 100; i++) g_ticks = g_ticks + (long)(size_t)context;
    return g_ticks > 7;
}

LONG WINAPI OnCrash(EXCEPTION_POINTERS *info) {
    g_ticks = info->ExceptionRecord->ExceptionCode;
    return g_ticks == 3 ? EXCEPTION_EXECUTE_HANDLER : EXCEPTION_CONTINUE_SEARCH;
}

// Handed to an API but also called by the program, so its role alone does not name it.
NOINLINE DWORD WINAPI Shared(void *context) {
    g_ticks = g_ticks * 3 + (long)(size_t)context;
    return g_ticks ^ 0x55;
}

// --- Exported jumps ---

extern "C" NOINLINE int ScoreBody(int kills, int deaths) {
    g_ticks = g_ticks + kills;
    return kills * 100 - deaths * 25 + (g_mode ? kills * deaths : 0);
}
extern "C" NOINLINE int FoldedBody(int value) {
    g_ticks = g_ticks - value;
    return value * 77 + (g_mode ? 13 : value);
}
EXPORT __attribute__((naked)) int Score(int, int) { __asm__("jmp ScoreBody"); }
// Two exports for one body: neither name is more right than the other.
EXPORT __attribute__((naked)) int FirstName(int) { __asm__("jmp FoldedBody"); }
EXPORT __attribute__((naked)) int SecondName(int) { __asm__("jmp FoldedBody"); }

// --- Return types ---

// Sets only AL, so what is above it is left over from before.
EXPORT __attribute__((naked)) bool IsPaused() {
    __asm__("cmpb $0, g_mode_alias(%rip)\n"
            "movb $1, %al\n"
            "jne 1f\n"
            "xorb %al, %al\n"
            "1: ret");
}
extern "C" volatile unsigned char g_mode_alias;
volatile unsigned char g_mode_alias = 1;

// Returns a truth value as an int, which its callers read whole.
NOINLINE int HasTicks() { return g_ticks != 0; }

EXPORT int CountTicks(int step) {
    int total = HasTicks();
    if (total) total = step + g_mode;
    return total;
}

// --- Prototypes ---

#ifdef LARGE
// Ghidra recovers no prototypes while analyzing a program over 2 MB.
EXPORT const char g_padding[3 << 20] = {1};
#endif
extern "C" NOINLINE float Blend(int weight, float from, float to) {
    g_ticks = g_ticks + weight;
    return from + (to - from) * (float)weight;
}
EXPORT float Middle(float from, float to) { return Blend(g_mode, to, from) * 2; }

// --- Globals ---

struct Pair {
    long long first;
    long long second;
};
Pair g_pair;
// Written with one size only, and nothing refers to its later bytes.
EXPORT void SetPair(long long first, long long second) {
    g_pair.first = first;
    g_pair.second = second;
}
EXPORT long long SumPair() { return g_pair.first + g_pair.second; }

#ifdef CLASSES
// --- Constructors ---

class Weapon {
public:
    int ammo;
    NOINLINE explicit Weapon(int rounds);
    virtual int Fire();
    virtual ~Weapon();
};
class Rifle : public Weapon {
public:
    int zoom;
    NOINLINE Rifle(int rounds, int scope);
    NOINLINE explicit Rifle(int rounds);
    int Fire() override;
};
Weapon::Weapon(int rounds) : ammo(rounds) { g_ticks = g_ticks + rounds; }
NOINLINE Weapon::~Weapon() { g_ticks = g_ticks - ammo; }
int Weapon::Fire() { return --ammo; }
Rifle::Rifle(int rounds, int scope) : Weapon(rounds), zoom(scope) { g_mode = scope; }
Rifle::Rifle(int rounds) : Weapon(rounds * 2), zoom(4) { g_ticks = rounds; }
int Rifle::Fire() { return ammo -= zoom; }

EXPORT int Shoot(int rounds) {
    Weapon *all[] = {new Weapon(rounds), new Rifle(rounds, 2), new Rifle(rounds)};
    int left = 0;
    for (Weapon *one : all) {
        left += one->Fire();
        delete one;
    }
    return left;
}
#endif

int main(int argc, char **argv) {
    SetUnhandledExceptionFilter(OnCrash);
    HANDLE thread = CreateThread(nullptr, 0, Worker, argv, 0, nullptr);
    HANDLE other = CreateThread(nullptr, 0, Shared, argv, 0, nullptr);
    char *copy = (char *)malloc(argc * 16);
    snprintf(copy, argc * 16, "%s %lu", argv[0], Shared(copy));
    puts(copy);
    WaitForSingleObject(thread, INFINITE);
    WaitForSingleObject(other, INFINITE);
    free(copy);
    return CountTicks(argc) + (IsPaused() ? 1 : 2);
}
