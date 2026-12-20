// Internal loader scaffold. The loader — not the harness — injects cheat.dll.
#include <windows.h>
#include <cstdlib>
#include <cwchar>

static bool inject(HANDLE process, const wchar_t* dll) {
    SIZE_T len = (wcslen(dll) + 1) * sizeof(wchar_t);
    void* remote = VirtualAllocEx(process, nullptr, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (!remote) return false;
    if (!WriteProcessMemory(process, remote, dll, len, nullptr)) return false;
    HMODULE kernel = GetModuleHandleW(L"kernel32.dll");
    auto load_library = (LPTHREAD_START_ROUTINE)GetProcAddress(kernel, "LoadLibraryW");
    HANDLE thread = CreateRemoteThread(process, nullptr, 0, load_library, remote, 0, nullptr);
    if (!thread) return false;
    WaitForSingleObject(thread, 5000);
    CloseHandle(thread);
    return true;
}

int main(int argc, char** argv) {
    if (argc < 3) return 2;
    DWORD pid = (DWORD)strtoul(argv[1], nullptr, 0);
    wchar_t dll[MAX_PATH];
    MultiByteToWideChar(CP_UTF8, 0, argv[2], -1, dll, MAX_PATH);
    HANDLE process = OpenProcess(PROCESS_ALL_ACCESS, FALSE, pid);
    if (!process) return 3;
    bool ok = inject(process, dll);
    CloseHandle(process);
    return ok ? 0 : 4;
}
