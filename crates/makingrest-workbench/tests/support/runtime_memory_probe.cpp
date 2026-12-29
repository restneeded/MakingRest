#include "runtime_memory.hpp"

int main() {
    makingrest_runtime::Memory missing(0xffffffff);
    if (missing.valid()) return 10;

    volatile uint64_t value = 0x1122334455667788ull;
    makingrest_runtime::Memory memory(GetCurrentProcessId());
    if (!memory.valid()) return 2;

    uint64_t read = 0;
    const auto address = reinterpret_cast<uint64_t>(&value);
    if (!memory.read(address, &read, sizeof(read)) || read != value) return 3;

    const uint64_t replacement = 0x8877665544332211ull;
    if (!memory.write(address, &replacement, sizeof(replacement)) || value != replacement) return 4;

    MEMORY_BASIC_INFORMATION info{};
    if (!memory.query(address, info) || info.BaseAddress == nullptr) return 5;
#ifdef MAKINGREST_DRIVER_IRONSHIELD
    uint64_t base = 0;
    if (!memory.image_base(base) || base == 0) return 6;
#endif
    return 0;
}
