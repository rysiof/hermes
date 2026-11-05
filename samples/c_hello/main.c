/* The smallest C sample: a greeting, what clang built it for, and a little of the C library and of
 * hermes.h, on every board with a C toolchain.
 *
 *     bazel run //samples/c_hello:c_hello_qemu_riscv64
 */
#include <hermes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const char *target(void) {
#if defined(__aarch64__)
    return "aarch64";
#elif defined(__arm__)
    return "arm";
#elif defined(__riscv) && __riscv_xlen == 64
    return "riscv64";
#elif defined(__riscv)
    return "riscv32";
#elif defined(__x86_64__)
    return "x86_64";
#elif defined(__i386__)
    return "x86";
#elif defined(__mips__)
    return "mips";
#else
    return "unknown";
#endif
}

static void doubler(void *arg) {
    int *value = arg;
    *value *= 2;
    hermes_printk("on another thread: doubled to %d\n", *value);
}

int main(int argc, char **argv) {
    printf("Hello World! This is C on Hermes.\n");
    printf("program: %s, with %d argument(s)\n", argv[0], argc - 1);
    printf("compiled by clang %d.%d for %s, %u-bit, %s endian\n", __clang_major__, __clang_minor__, target(),
           (unsigned)(sizeof(void *) * 8), __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__ ? "big" : "little");

    char *greeting = malloc(64);
    snprintf(greeting, 64, "%s, %s", "from", "the heap");
    printf("%s, %zu bytes\n", greeting, strlen(greeting));
    free(greeting);

    printf("pi is about %.5f, and e about %.3e\n", 3.14159265358979, 2.718281828);

    int value = 21;
    hermes_thread_t thread;
    if (hermes_thread_create(&thread, doubler, &value, 2048, 5) != 0 || hermes_thread_join(thread, HERMES_FOREVER) != 0) {
        printf("no thread\n");
        return 1;
    }
    printf("joined it: %d\n", value);
    printf("uptime: %lld ms\n", (long long)hermes_uptime_ms());
    return 0;
}
