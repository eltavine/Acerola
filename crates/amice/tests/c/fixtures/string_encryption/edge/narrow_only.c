// Keep the marker short enough for LLVM to evaluate a constructor at O2.
#include <stdio.h>

#ifdef INDIRECT_LITERAL
static const char *volatile message = "SIMD_O2_BUG_MARKER";
#endif

int main(void) {
#ifndef INDIRECT_LITERAL
    const char *message = "SIMD_O2_BUG_MARKER";
#endif
    printf("%s\n", message);
    return 0;
}
