/* The C library's own C, on every board with a C toolchain: strings, conversions, sorting, formatting, the
 * heap, errno and the calendar. Floating point goes through varargs and back, which is where a target's ABI
 * and clang's flags for it would disagree if they did. */
#include <ctype.h>
#include <errno.h>
#include <hermes/test.h>
#include <inttypes.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <time.h>
#include <unistd.h>


static void strings(void) {
    char buffer[32];
    CHECK_EQ(strlen(""), 0);
    CHECK_EQ(strlen("hermes"), 6);
    CHECK_EQ(strnlen("hermes", 3), 3);
    CHECK_STR(strcpy(buffer, "abc"), "abc");
    CHECK_STR(strcat(buffer, "def"), "abcdef");
    CHECK_STR(strncat(buffer, "ghijk", 2), "abcdefgh");
    CHECK(strcmp("abc", "abd") < 0);
    CHECK(strcmp("b", "a") > 0);
    CHECK(strcmp("\xff", "a") > 0);
    CHECK_EQ(strncmp("abcx", "abcy", 3), 0);
    CHECK_EQ(strcasecmp("HeLLo", "hello"), 0);
    CHECK(strchr("hello", 'l') == &"hello"[2] || *strchr("hello", 'l') == 'l');
    const char *s = "hello";
    CHECK(strchr(s, 'l') == s + 2);
    CHECK(strrchr(s, 'l') == s + 3);
    CHECK(strchr(s, '\0') == s + 5);
    CHECK(strchr(s, 'z') == NULL);
    CHECK(strstr("needle in a haystack", "hay") != NULL);
    CHECK_STR(strstr("needle in a haystack", "hay"), "haystack");
    CHECK(strstr("abc", "abd") == NULL);
    CHECK_EQ(strspn("aaabc", "a"), 3);
    CHECK_EQ(strcspn("abc;def", ";"), 3);
    memset(buffer, 'x', sizeof(buffer));
    strncpy(buffer, "ab", 5);
    CHECK(buffer[2] == '\0' && buffer[4] == '\0' && buffer[5] == 'x');
    char tokens[] = "a,b,,c";
    char *save;
    CHECK_STR(strtok_r(tokens, ",", &save), "a");
    CHECK_STR(strtok_r(NULL, ",", &save), "b");
    CHECK_STR(strtok_r(NULL, ",", &save), "c");
    CHECK(strtok_r(NULL, ",", &save) == NULL);
    char *copy = strdup("duplicate");
    CHECK_STR(copy, "duplicate");
    free(copy);
    CHECK_STR(strerror(ENOENT), "No such file or directory");
    CHECK(memchr("abc", 'c', 3) != NULL && memchr("abc", 'd', 3) == NULL);
    CHECK(memcmp("abc", "abd", 3) < 0);
}

static void conversions(void) {
    char *end;
    CHECK_EQ(atoi("  -42xyz"), -42);
    CHECK_EQ(strtol("0x1f", &end, 0), 31);
    CHECK(*end == '\0');
    CHECK_EQ(strtol("0755", NULL, 0), 0755);
    CHECK_EQ(strtoul("zz", NULL, 36), 35 * 36 + 35);
    CHECK_EQ(strtoll("-9223372036854775808", NULL, 10), LLONG_MIN);
    errno = 0;
    CHECK_EQ(strtoll("9223372036854775808", NULL, 10), LLONG_MAX);
    CHECK_EQ(errno, ERANGE);
    errno = 0;
    CHECK(strtoull("18446744073709551615", NULL, 10) == ULLONG_MAX);
    CHECK_EQ(errno, 0);
    /* Past what 64 bits hold at all, not only past what the type does. */
    errno = 0;
    CHECK(strtoull("18446744073709551616", NULL, 10) == ULLONG_MAX);
    CHECK_EQ(errno, ERANGE);
    errno = 0;
    CHECK_EQ(strtoll("-99999999999999999999", NULL, 10), LLONG_MIN);
    CHECK_EQ(errno, ERANGE);
    CHECK_EQ(strtol("junk", &end, 10), 0);
    CHECK(strcmp(end, "junk") == 0);
    double d = strtod("  3.25e2rest", &end);
    CHECK(d == 325.0);
    CHECK_STR(end, "rest");
    CHECK(strtod("-0.125", NULL) == -0.125);
    CHECK(strtod("1e-3", NULL) > 0.000999 && strtod("1e-3", NULL) < 0.001001);
    CHECK(atof("2.5") == 2.5);
    CHECK_EQ(abs(-5), 5);
    CHECK_EQ(labs(-5L), 5);
    div_t q = div(17, 5);
    CHECK(q.quot == 3 && q.rem == 2);
}

static void character_classes(void) {
    CHECK(isdigit('7') && !isdigit('a'));
    CHECK(isalpha('Q') && !isalpha('1'));
    CHECK(isspace(' ') && isspace('\n') && !isspace('x'));
    CHECK(isxdigit('F') && isxdigit('a') && !isxdigit('g'));
    CHECK_EQ(toupper('a'), 'A');
    CHECK_EQ(tolower('Z'), 'z');
    CHECK(ispunct('!') && !ispunct('a'));
}

static int ascending(const void *a, const void *b) {
    int x = *(const int *)a, y = *(const int *)b;
    return (x > y) - (x < y);
}

static void sorting(void) {
    int values[] = {5, 3, 9, 1, 5, 0, -2, 8, 7, 6, 4, 2};
    size_t n = sizeof(values) / sizeof(values[0]);
    qsort(values, n, sizeof(int), ascending);
    for (size_t i = 1; i < n; i++) {
        CHECK(values[i - 1] <= values[i]);
    }
    int key = 7;
    int *found = bsearch(&key, values, n, sizeof(int), ascending);
    CHECK(found != NULL && *found == 7);
    key = 11;
    CHECK(bsearch(&key, values, n, sizeof(int), ascending) == NULL);
    unsigned seed = 1;
    int first = rand_r(&seed);
    seed = 1;
    CHECK_EQ(rand_r(&seed), first);
}

static void formatting(void) {
    char out[128];
    CHECK_EQ(snprintf(out, sizeof(out), "%d|%5d|%-4d|%04d", -12, 34, 5, 6), 19);
    CHECK_STR(out, "-12|   34|5   |0006");
    snprintf(out, sizeof(out), "%x %X %o %#x %u", 255, 255, 8, 16, 4000000000u);
    CHECK_STR(out, "ff FF 10 0x10 4000000000");
    snprintf(out, sizeof(out), "%lld %llu %" PRId64 " %zu", -9000000000LL, 18000000000ULL, (int64_t)-1, sizeof(int));
    CHECK_STR(out, "-9000000000 18000000000 -1 4");
    snprintf(out, sizeof(out), "[%s] [%10s] [%-3s] [%.2s] [%c]", "str", "right", "l", "cut", 'C');
    CHECK_STR(out, "[str] [     right] [l  ] [cu] [C]");
    /* Doubles through varargs, as every target's ABI passes them. */
    /* Not %g of exactly 1e-4, which eyalroz/printf gives as 1e-04 rather than 0.0001: see §7.46. */
    snprintf(out, sizeof(out), "%f %.2f %.0f %e %g %g", 1.5, -2.345, 2.5, 12345.678, 0.00012345, 1e20);
    CHECK_STR(out, "1.500000 -2.35 2 1.234568e+04 0.00012345 1e+20");
    snprintf(out, sizeof(out), "%8.3f|%-8.1f|", 3.14159, 2.0);
    CHECK_STR(out, "   3.142|2.0     |");
    CHECK_EQ(snprintf(NULL, 0, "%s and %d", "length", 12345), 16);
    CHECK_EQ(snprintf(out, 4, "truncated"), 9);
    CHECK_STR(out, "tru");
    snprintf(out, sizeof(out), "%p", (void *)0x1234);
    CHECK_STR(out, sizeof(void *) == 8 ? "0x0000000000001234" : "0x00001234");
    char *made;
    CHECK_EQ(asprintf(&made, "%s-%d", "heap", 7), 6);
    CHECK_STR(made, "heap-7");
    free(made);
}

static void scanning(void) {
    int a, b;
    char word[16];
    unsigned x;
    double d;
    CHECK_EQ(sscanf("12 -34 word 0x1f 2.5", "%d %d %15s %x %lf", &a, &b, word, &x, &d), 5);
    CHECK(a == 12 && b == -34 && strcmp(word, "word") == 0 && x == 31 && d == 2.5);
    char set[8];
    int n;
    CHECK_EQ(sscanf("key=value", "%7[^=]=%n", set, &n), 1);
    CHECK_STR(set, "key");
    CHECK_EQ(n, 4);
    CHECK_EQ(sscanf("", "%d", &a), EOF);
    CHECK_EQ(sscanf("abc", "%d", &a), 0);
}

static void heap(void) {
    char *p = malloc(100);
    CHECK(p != NULL);
    CHECK_EQ((uintptr_t)p % 16, 0);
    memset(p, 0xa5, 100);
    char *q = realloc(p, 1000);
    CHECK(q != NULL);
    CHECK_EQ((unsigned char)q[99], 0xa5);
    free(q);
    int *zeroes = calloc(64, sizeof(int));
    for (int i = 0; i < 64; i++) {
        CHECK_EQ(zeroes[i], 0);
    }
    free(zeroes);
    void *aligned = aligned_alloc(256, 100);
    CHECK(aligned != NULL);
    CHECK_EQ((uintptr_t)aligned % 256, 0);
    free(aligned);
    void *posix;
    CHECK_EQ(posix_memalign(&posix, 64, 10), 0);
    CHECK_EQ((uintptr_t)posix % 64, 0);
    free(posix);
    CHECK_EQ(posix_memalign(&posix, 3, 10), EINVAL);
    free(NULL);
    errno = 0;
    /* Kept in a volatile, or clang, knowing malloc, takes an allocation nothing uses as having succeeded. */
    void *volatile huge = malloc((size_t)-1 / 2);
    CHECK(huge == NULL);
    CHECK_EQ(errno, ENOMEM);
    /* Many small blocks, freed in another order, leave the heap as it was. */
    void *blocks[32];
    for (int i = 0; i < 32; i++) {
        blocks[i] = malloc((size_t)(i * 7 + 1));
        CHECK(blocks[i] != NULL);
    }
    for (int i = 0; i < 32; i += 2) {
        free(blocks[i]);
    }
    for (int i = 1; i < 32; i += 2) {
        free(blocks[i]);
    }
}

static void calendar(void) {
    time_t t = 951782400; /* 2000-02-29 00:00:00 UTC */
    struct tm tm;
    gmtime_r(&t, &tm);
    CHECK(tm.tm_year == 100 && tm.tm_mon == 1 && tm.tm_mday == 29 && tm.tm_wday == 2 && tm.tm_yday == 59);
    t = -1;
    gmtime_r(&t, &tm);
    CHECK(tm.tm_year == 69 && tm.tm_mon == 11 && tm.tm_mday == 31 && tm.tm_hour == 23 && tm.tm_sec == 59);
    struct tm when = {.tm_year = 124, .tm_mon = 13, .tm_mday = 1, .tm_hour = 12};
    t = timegm(&when);
    CHECK_EQ(t, 1738411200); /* 2025-02-01 12:00, carried from the 14th month of 2024 */
    char text[64];
    CHECK(strftime(text, sizeof(text), "%Y-%m-%d %H:%M:%S %a %j", &when) > 0);
    CHECK_STR(text, "2025-02-01 12:00:00 Sat 032");
    t = 4102444800LL; /* past 2038, which a 32-bit time_t couldn't hold */
    gmtime_r(&t, &tm);
    CHECK_EQ(tm.tm_year, 200);
}

static void error_numbers(void) {
    errno = 0;
    CHECK_EQ(close(-1), -1);
    CHECK_EQ(errno, EBADF);
    errno = 0;
    CHECK_EQ(write(42, "x", 1), -1);
    CHECK_EQ(errno, EBADF);
    CHECK_EQ(write(1, "", 0), 0);
    CHECK(isatty(1));
}

static const struct hermes_test_case cases[] = {
    HERMES_CASE(strings),     HERMES_CASE(conversions), HERMES_CASE(character_classes),
    HERMES_CASE(sorting),     HERMES_CASE(formatting),  HERMES_CASE(scanning),
    HERMES_CASE(heap),        HERMES_CASE(calendar),    HERMES_CASE(error_numbers),
};

int main(void) { return hermes_test_run("c_libc", cases, HERMES_CASES(cases)); }
