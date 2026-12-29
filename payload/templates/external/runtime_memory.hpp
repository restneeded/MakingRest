// Fixed runtime memory transport for a generated External cheat.
// BuildSpec.driver selects the implementation; a failed selected transport never falls back
// to ordinary process access.
#pragma once

#include <windows.h>
#include <cstdint>

// Uploaded drivers are integrated by the generated cheat from their own package. Do not expose
// the ordinary Process implementation for a custom selection.
#ifndef MAKINGREST_DRIVER_CUSTOM

#ifdef MAKINGREST_DRIVER_IRONSHIELD
#include "ironshield/tvk.h"
#endif

namespace makingrest_runtime {

class Memory {
public:
    explicit Memory(DWORD pid) : pid_(pid) {
#ifdef MAKINGREST_DRIVER_IRONSHIELD
        if (!open_driver()) return;
        tvk_arguments args{};
        args.open_process.process = pid_;
        args.open_process.access = PROCESS_ALL_ACCESS;
        args.open_process.result = reinterpret_cast<uint64_t*>(&process_);
#ifdef IRONSHIELD_LEGACY
        const BOOL legacy = TRUE;
#else
        const BOOL legacy = FALSE;
#endif
        if (!tvk_send(&client_, TVK_OPEN_PROCESS, &args, legacy, nullptr, 0, nullptr)) {
            tvk_close(&client_);
            process_ = nullptr;
        }
#else
        process_ = OpenProcess(PROCESS_ALL_ACCESS, FALSE, pid_);
#endif
    }

    ~Memory() {
#ifdef MAKINGREST_DRIVER_IRONSHIELD
        if (process_) CloseHandle(process_);
        tvk_close(&client_);
#else
        if (process_) CloseHandle(process_);
#endif
    }

    Memory(const Memory&) = delete;
    Memory& operator=(const Memory&) = delete;

    bool valid() const { return process_ != nullptr; }

    bool read(uint64_t address, void* buffer, SIZE_T size) const {
        if (!process_) return false;
#ifdef MAKINGREST_DRIVER_IRONSHIELD
        tvk_arguments args{};
        args.read_memory.handle = reinterpret_cast<uint64_t>(process_);
        args.read_memory.address = address;
        args.read_memory.minimum_size = size;
        args.read_memory.buffer = buffer;
        args.read_memory.capacity = size;
#ifdef IRONSHIELD_LEGACY
        const BOOL legacy = TRUE;
#else
        const BOOL legacy = FALSE;
#endif
        return tvk_send(&client_, TVK_READ_MEMORY, &args, legacy, nullptr, 0, nullptr) == TRUE;
#else
        SIZE_T done = 0;
        return ReadProcessMemory(process_, reinterpret_cast<LPCVOID>(address), buffer, size, &done)
            && done == size;
#endif
    }

    bool write(uint64_t address, const void* buffer, SIZE_T size) const {
        if (!process_) return false;
        SIZE_T done = 0;
        return WriteProcessMemory(process_, reinterpret_cast<LPVOID>(address), buffer, size, &done)
            && done == size;
    }

    bool query(uint64_t address, MEMORY_BASIC_INFORMATION& info) const {
        if (!process_) return false;
#ifdef MAKINGREST_DRIVER_IRONSHIELD
        tvk_arguments args{};
        args.query_memory.handle = reinterpret_cast<uint64_t>(process_);
        args.query_memory.address = address;
        args.query_memory.result = &info;
#ifdef IRONSHIELD_LEGACY
        const BOOL legacy = TRUE;
#else
        const BOOL legacy = FALSE;
#endif
        return tvk_send(&client_, TVK_QUERY_MEMORY, &args, legacy, nullptr, 0, nullptr) == TRUE;
#else
        return VirtualQueryEx(process_, reinterpret_cast<LPCVOID>(address), &info, sizeof(info)) == sizeof(info);
#endif
    }

    bool image_base(uint64_t& base) const {
        if (!process_) return false;
#ifdef MAKINGREST_DRIVER_IRONSHIELD
        tvk_arguments args{};
        args.image_base.process = pid_;
        args.image_base.result = &base;
#ifdef IRONSHIELD_LEGACY
        const BOOL legacy = TRUE;
#else
        const BOOL legacy = FALSE;
#endif
        return tvk_send(&client_, TVK_IMAGE_BASE, &args, legacy, nullptr, 0, nullptr) == TRUE;
#else
        // Ordinary process builds retain their existing module-enumeration path. This method is
        // provided for fixed adapters; generated process code need not call it.
        (void)base;
        return false;
#endif
    }

private:
#ifdef MAKINGREST_DRIVER_IRONSHIELD
    bool open_driver() {
        // Ironshield derives its device name from the registered service (for example TVK_1_1),
        // not from the tvk.sys filename. Try every registered instance; never substitute Process.
        HKEY services = nullptr;
        if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"SYSTEM\\CurrentControlSet\\Services", 0,
                          KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE, &services) != ERROR_SUCCESS) {
            return false;
        }
        for (DWORD index = 0;; ++index) {
            WCHAR name[256];
            DWORD name_size = static_cast<DWORD>(_countof(name));
            const LONG status = RegEnumKeyExW(services, index, name, &name_size, nullptr,
                                              nullptr, nullptr, nullptr);
            if (status == ERROR_NO_MORE_ITEMS) break;
            if (status != ERROR_SUCCESS) continue;
            HKEY service = nullptr;
            if (RegOpenKeyExW(services, name, 0, KEY_QUERY_VALUE, &service) != ERROR_SUCCESS) continue;
            WCHAR image[1024];
            DWORD bytes = sizeof(image);
            DWORD type = 0;
            const LONG read = RegQueryValueExW(service, L"ImagePath", nullptr, &type,
                                               reinterpret_cast<LPBYTE>(image), &bytes);
            RegCloseKey(service);
            if (read == ERROR_SUCCESS && (type == REG_SZ || type == REG_EXPAND_SZ) &&
                bytes >= sizeof(WCHAR) * 8) {
                image[_countof(image) - 1] = L'\0';
                if (wcsstr(image, L"tvk.sys") && tvk_open(&client_, name)) {
                    RegCloseKey(services);
                    return true;
                }
            }
        }
        RegCloseKey(services);
        return false;
    }
#endif

    DWORD pid_ = 0;
    HANDLE process_ = nullptr;
#ifdef MAKINGREST_DRIVER_IRONSHIELD
    mutable tvk_client client_{};
#endif
};

} // namespace makingrest_runtime

#endif // MAKINGREST_DRIVER_CUSTOM
