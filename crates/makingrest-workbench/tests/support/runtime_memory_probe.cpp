#include "runtime_memory.hpp"

int main() {
    makingrest_runtime::Memory memory(GetCurrentProcessId());
#ifdef MAKINGREST_DRIVER_IRONSHIELD
    // The compile test does not require tvk.sys to be installed.
    return 0;
#else
    return memory.valid() ? 0 : 1;
#endif
}
