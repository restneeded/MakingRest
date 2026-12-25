// A program for the live test of runtime signatures. It has the C runtime linked into it, as
// most games do, so nothing in the file says which functions are the runtime's.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define NOINLINE __declspec(noinline)

volatile int g_seed = 7;
int g_scores[32];

// --- The program's own code, in the shapes a runtime has as well: loops over text and
// memory, a table search, an allocation. None of it may get the name of a runtime function.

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
    return -1;
}
NOINLINE char *MakeLabel(int score) {
    char *label = (char *)malloc(64);
    if (!label) exit(3);
    snprintf(label, 64, "score %d of %d", score, g_seed);
    return label;
}
NOINLINE void OnExit() { g_seed = g_seed * 31 + g_scores[3]; }

int main(int argc, char **argv) {
    atexit(OnExit);
    for (int i = 0; i < 32; i++) g_scores[i] = i * argc + g_seed;
    char *label = MakeLabel(FindScore(argc * 9 + 7));
    char *copy = (char *)calloc(1, 65);
    if (copy) CopyReversed(copy, label, strlen(label));
    printf("%s %s %zu %f\n", label, copy, CountLetters(argv[0]), atof(argv[argc - 1]));
    free(label);
    free(copy);
    return fflush(stdout);
}
