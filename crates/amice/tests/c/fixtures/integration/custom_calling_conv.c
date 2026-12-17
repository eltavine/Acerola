#include <stdio.h>

#define OBFUSCATE_CC __attribute__((annotate("+custom_calling_conv"), noinline))

static OBFUSCATE_CC int internal_add(int a, int b) {
    return a + b;
}

OBFUSCATE_CC int external_multiply(int a, int b) {
    return a * b;
}

static OBFUSCATE_CC int address_taken_add(int a) {
    return a + 1;
}

static int (*volatile address_taken_ref)(int) = address_taken_add;

int main(void) {
    int internal_result = internal_add(10, 20);
    int external_result = external_multiply(5, 6);
    int indirect_result = address_taken_ref(40);
    printf("internal=%d external=%d indirect=%d\n", internal_result, external_result, indirect_result);
    return 0;
}
