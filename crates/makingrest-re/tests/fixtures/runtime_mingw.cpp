// A program for the live test of MinGW runtime signatures, for 32 and 64 bits. The runtime is
// linked into it and its symbols are stripped, so nothing in the file says what is whose.
// The libraries it is linked to come without headers, so what it uses is declared here.
#define NOINLINE __attribute__((noinline))
typedef decltype(sizeof(0)) size_t;

extern "C" {
int __mingw_printf(const char *format, ...);
int __mingw_snprintf(char *to, size_t size, const char *format, ...);
int __mingw_sscanf(const char *text, const char *format, ...);
double __mingw_strtod(const char *text, char **end);
long double powl(long double base, long double exponent);
char *__cxa_demangle(const char *name, char *to, size_t *size, int *status);
int pthread_mutex_lock(void *mutex);
int pthread_mutex_unlock(void *mutex);
int pthread_create(void *thread, const void *attributes, void *(*run)(void *), void *argument);
int pthread_join(size_t thread, void **result);
void *malloc(size_t size);
void free(void *memory);
size_t strlen(const char *text);
__attribute__((noreturn)) void exit(int code);
void *_onexit(void (*handler)());
void _pei386_runtime_relocator();
void __main();
}
namespace std {
struct ios_base {
    // Its constructor sets up `cout` and the like, and with them most of what streams need.
    struct Init {
        Init();
        ~Init();
    };
};
}

volatile int g_seed = 7;
int g_scores[32];
void *g_lock;

// --- The program's own code, in the shapes a runtime has as well: loops over text and
// memory, a table search, a wrapper of an allocation, a thread. None of it may get the name
// of a runtime function.
namespace game {
NOINLINE size_t CountLetters(const char *text) {
    size_t count = 0;
    for (; *text; text++) count += (*text | 32) >= 'a' && (*text | 32) <= 'z';
    return count + g_seed;
}
NOINLINE void CopyReversed(char *to, const char *from, size_t length) {
    for (size_t i = 0; i < length; i++) to[i] = from[length - 1 - i] ^ (char)g_seed;
    to[length] = 0;
}
NOINLINE int FindScore(int wanted) {
    int low = 0, high = 31;
    while (low <= high) {
        int middle = (low + high) / 2;
        if (g_scores[middle] == wanted) return middle;
        if (g_scores[middle] < wanted) low = middle + 1;
        else high = middle - 1;
    }
    throw wanted;
}
NOINLINE char *MakeLabel(int score) {
    char *label = (char *)malloc(64);
    if (!label) exit(3);
    __mingw_snprintf(label, 64, "score %d of %d", score, g_seed);
    return label;
}
NOINLINE void *Work(void *argument) {
    pthread_mutex_lock(&g_lock);
    g_seed = g_seed * 31 + *(int *)argument;
    pthread_mutex_unlock(&g_lock);
    return argument;
}
NOINLINE int Safe(int wanted) {
    try {
        return FindScore(wanted);
    } catch (int missing) {
        return -missing;
    }
}
NOINLINE int Play(int argc) {
    static std::ios_base::Init streams;
    for (int i = 0; i < 32; i++) g_scores[i] = i * argc + g_seed;
    char *label = MakeLabel(Safe(argc * 9 + 7));
    char *copy = new char[65];
    CopyReversed(copy, label, strlen(label));
    size_t thread = 0;
    int status = 0, parsed = 0;
    if (!pthread_create(&thread, nullptr, Work, &argc)) pthread_join(thread, nullptr);
    char *plain = __cxa_demangle("_ZN4game4PlayEi", nullptr, nullptr, &status);
    __mingw_sscanf(label, "score %d", &parsed);
    __mingw_printf("%s %s %s %d %f %Lf\n", label, copy, plain, parsed + (int)CountLetters(label),
        __mingw_strtod(label + 6, nullptr), powl(argc, 0.5L));
    free(label);
    free(plain);
    delete[] copy;
    return status;
}
}

#ifdef HAS_STARTUP
int main(int argc, char **) { return game::Play(argc); }
#else
// Some of the libraries have no startup code. The runtime's part of it is called as usual.
extern "C" int atexit(void (*handler)()) { return _onexit(handler) ? 0 : -1; }
extern "C" __attribute__((force_align_arg_pointer)) void mainCRTStartup() {
    _pei386_runtime_relocator();
    __main();
    exit(game::Play(1));
}
#endif
