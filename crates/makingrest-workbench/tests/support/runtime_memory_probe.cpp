#include "runtime_memory.hpp"
#include <cstdio>

int wmain(int argc, wchar_t** argv) {
    volatile uint64_t value = 0x1122334455667788ull;
    const auto own_address = reinterpret_cast<uint64_t>(&value);
#ifdef MAKINGREST_DRIVER_IRONSHIELD
    if (argc == 2 && wcscmp(argv[1], L"child") == 0) {
        makingrest_runtime::Memory missing(0xffffffff);
        if (missing.valid()) return 10;
        printf("%llx\n", static_cast<unsigned long long>(own_address));
        fflush(stdout);
        Sleep(INFINITE);
        return 0;
    }

    HANDLE read_pipe = nullptr;
    HANDLE write_pipe = nullptr;
    if (!CreatePipe(&read_pipe, &write_pipe, nullptr, 0)) return 12;
    SetHandleInformation(read_pipe, HANDLE_FLAG_INHERIT, 0);
    SetHandleInformation(write_pipe, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);

    WCHAR path[32768];
    WCHAR command[32768];
    GetModuleFileNameW(nullptr, path, _countof(path));
    swprintf(command, _countof(command), L"\"%ls\" child", path);
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = nullptr;
    startup.hStdOutput = write_pipe;
    startup.hStdError = write_pipe;
    PROCESS_INFORMATION child{};
    if (!CreateProcessW(nullptr, command, nullptr, nullptr, TRUE, 0,
                        nullptr, nullptr, &startup, &child)) return 13;
    CloseHandle(write_pipe);
    char text[64]{};
    DWORD bytes = 0;
    if (!ReadFile(read_pipe, text, sizeof(text) - 1, &bytes, nullptr)) return 14;
    CloseHandle(read_pipe);
    unsigned long long child_address = 0;
    if (sscanf_s(text, "%llx", &child_address) != 1) return 15;
    makingrest_runtime::Memory memory(child.dwProcessId);
    const auto address = static_cast<uint64_t>(child_address);
#else
    (void)argc;
    (void)argv;
    makingrest_runtime::Memory missing(0xffffffff);
    if (missing.valid()) return 10;
    makingrest_runtime::Memory memory(GetCurrentProcessId());
    const auto address = own_address;
#endif
    if (!memory.valid()) return 2;

    uint64_t read = 0;
    if (!memory.read(address, &read, sizeof(read)) || read != value) return 3;

    const uint64_t replacement = 0x8877665544332211ull;
    if (!memory.write(address, &replacement, sizeof(replacement))) return 4;
    read = 0;
    if (!memory.read(address, &read, sizeof(read)) || read != replacement) return 4;

    MEMORY_BASIC_INFORMATION info{};
    if (!memory.query(address, info) || info.BaseAddress == nullptr) return 5;
#ifdef MAKINGREST_DRIVER_IRONSHIELD
    uint64_t base = 0;
    if (!memory.image_base(base) || base == 0) return 6;
    TerminateProcess(child.hProcess, 0);
    CloseHandle(child.hThread);
    CloseHandle(child.hProcess);
#endif
    return 0;
}
