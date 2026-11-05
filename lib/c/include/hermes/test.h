/* Tests in C, reported as the Rust harness reports them (docs/DESIGN.md §10.3), for the runner to judge:
 *
 *     static void adds(void) { CHECK_EQ(1 + 1, 2); }
 *     static const struct hermes_test_case cases[] = { HERMES_CASE(adds) };
 *     int main(void) { return hermes_test_run("suite", cases, HERMES_CASES(cases)); }
 *
 * A failed check prints the case's failure, with where and what, and ends the image as failed. */
#ifndef HERMES_TEST_H
#define HERMES_TEST_H

#include <hermes/_cdefs.h>
#include <stddef.h>

__HERMES_BEGIN_DECLS

struct hermes_test_case {
    const char *name;
    void (*run)(void);
};

#define HERMES_CASE(function) {#function, function}
#define HERMES_CASES(array) (sizeof(array) / sizeof((array)[0]))

int hermes_test_run(const char *suite, const struct hermes_test_case *cases, size_t count);
__HERMES_NORETURN void hermes_test_fail(const char *file, int line, const char *what, long long got, long long wanted, int compared);
__HERMES_NORETURN void hermes_test_fail_str(const char *file, int line, const char *what, const char *got, const char *wanted);
int __hermes_test_strcmp(const char *a, const char *b);

#define CHECK(condition) \
    ((condition) ? (void)0 : hermes_test_fail(__FILE__, __LINE__, #condition, 0, 0, 0))
#define CHECK_EQ(got, wanted)                                                      \
    do {                                                                           \
        long long __got = (long long)(got), __wanted = (long long)(wanted);        \
        if (__got != __wanted)                                                     \
            hermes_test_fail(__FILE__, __LINE__, #got " == " #wanted, __got, __wanted, 1); \
    } while (0)
#define CHECK_STR(got, wanted)                                                     \
    do {                                                                           \
        const char *__got = (got), *__wanted = (wanted);                           \
        if (__hermes_test_strcmp(__got, __wanted) != 0)                            \
            hermes_test_fail_str(__FILE__, __LINE__, #got " == " #wanted, __got, __wanted); \
    } while (0)

__HERMES_END_DECLS

#endif
