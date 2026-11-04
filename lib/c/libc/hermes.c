/* The parts of hermes.h and hermes/test.h that take a format, which only C can. */
#include <hermes.h>
#include <hermes/test.h>
#include <printf/printf.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "internal.h"

int hermes_vprintk(const char *format, va_list args) {
    char line[160];
    va_list again;
    va_copy(again, args);
    int n = vsnprintf_(line, sizeof(line), format, args);
    if (n >= 0 && (size_t)n < sizeof(line)) {
        __hermes_console_write(line, (size_t)n);
    } else if (n >= 0) {
        /* Longer than the line: from the heap, so that it still goes out as one message. */
        char *all = malloc((size_t)n + 1);
        if (all != NULL) {
            vsnprintf_(all, (size_t)n + 1, format, again);
            __hermes_console_write(all, (size_t)n);
            free(all);
        } else {
            __hermes_console_write(line, sizeof(line) - 1);
        }
    }
    va_end(again);
    return n;
}

int hermes_printk(const char *format, ...) {
    va_list args;
    va_start(args, format);
    int n = hermes_vprintk(format, args);
    va_end(args);
    return n;
}

void hermes_log(int level, const char *format, ...) {
    char message[160];
    va_list args;
    va_start(args, format);
    int n = vsnprintf_(message, sizeof(message), format, args);
    va_end(args);
    if (n < 0) {
        return;
    }
    __hermes_log_write(level, message, (size_t)n < sizeof(message) ? (size_t)n : sizeof(message) - 1);
}

/* The test harness, printing what tools/qemu_runner reads. */
static const char *current_case = "<none>";

int hermes_test_run(const char *suite, const struct hermes_test_case *cases, size_t count) {
    printf("HERMES-TEST-BEGIN suite=%s cases=%u\n", suite, (unsigned)count);
    for (size_t i = 0; i < count; i++) {
        current_case = cases[i].name;
        cases[i].run();
        printf("HERMES-CASE name=%s result=PASS\n", cases[i].name);
    }
    printf("HERMES-TEST-END passed=%u failed=0 skipped=0\n", (unsigned)count);
    return 0;
}

int __hermes_test_strcmp(const char *a, const char *b) {
    if (a == NULL || b == NULL) {
        return a != b;
    }
    return strcmp(a, b);
}

void hermes_test_fail_str(const char *file, int line, const char *what, const char *got, const char *wanted) {
    printf("check failed: %s: \"%s\", not \"%s\"\n", what, got ? got : "(null)", wanted ? wanted : "(null)");
    printf("HERMES-CASE name=%s result=FAIL file=%s line=%d\n", current_case, file, line);
    exit(1);
}

void hermes_test_fail(const char *file, int line, const char *what, long long got, long long wanted, int compared) {
    if (compared) {
        printf("check failed: %s: %lld, not %lld\n", what, got, wanted);
    } else {
        printf("check failed: %s\n", what);
    }
    printf("HERMES-CASE name=%s result=FAIL file=%s line=%d\n", current_case, file, line);
    exit(1);
}
