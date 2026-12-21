/* <stdlib.h>, but for the heap, which is lib/c/src/heap.rs on the kernel's. */
#include <ctype.h>
#include <errno.h>
#include <hermes.h>
#include <inttypes.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>

#include "internal.h"

/* exit's work, as the C standard orders it: atexit's functions last registered first, then streams.
 *
 * One list for atexit and __cxa_atexit, which is how C++ has the destructors of static objects run: the
 * compiler registers each as its object's constructor finishes, so that they run in the reverse of that,
 * in among atexit's own, as the C++ standard orders it. The first 32 are here, as C asks for at least; any
 * more are in blocks from the heap, a program with many static objects being what needs them. */
#define ATEXIT_BLOCK 32
struct exit_function {
    void (*function)(void *);
    void *argument;
};
struct exit_block {
    struct exit_block *previous;
    int count;
    struct exit_function functions[ATEXIT_BLOCK];
};
static struct exit_block first_exit_block;
static struct exit_block *exit_block = &first_exit_block;
static hermes_mutex_t exit_lock = HERMES_MUTEX_INIT;

int __cxa_atexit(void (*function)(void *), void *argument, void *dso) {
    (void)dso;
    int result = 0;
    hermes_mutex_lock(&exit_lock, HERMES_FOREVER);
    if (exit_block->count == ATEXIT_BLOCK) {
        struct exit_block *block = calloc(1, sizeof(*block));
        if (block == NULL) {
            result = -1;
        } else {
            block->previous = exit_block;
            exit_block = block;
        }
    }
    if (result == 0) {
        struct exit_function *entry = &exit_block->functions[exit_block->count++];
        entry->function = function;
        entry->argument = argument;
    }
    hermes_mutex_unlock(&exit_lock);
    return result;
}

static void call_atexit_function(void *function) { ((void (*)(void))function)(); }

int atexit(void (*function)(void)) { return __cxa_atexit(call_atexit_function, (void *)function, NULL); }

/* The last one registered that hasn't run, taken off the list, so that one registered by the function
 * itself is next. False when there are none left. */
static int take_exit_function(struct exit_function *out) {
    int found = 0;
    hermes_mutex_lock(&exit_lock, HERMES_FOREVER);
    while (exit_block->count == 0 && exit_block->previous != NULL) {
        exit_block = exit_block->previous;
    }
    if (exit_block->count > 0) {
        *out = exit_block->functions[--exit_block->count];
        found = 1;
    }
    hermes_mutex_unlock(&exit_lock);
    return found;
}

/* What exit does instead of ending the image, if something's set it: a harness running several programs in
 * one image, as tests/c's of the Open POSIX Test Suite does, where each one's exit ends only that one. It
 * mustn't return. */
void (*__hermes_exit_hook)(int status);

void exit(int status) {
    if (__hermes_exit_hook != NULL) {
        __hermes_exit_hook(status);
    }
    struct exit_function next;
    while (take_exit_function(&next)) {
        next.function(next.argument);
    }
    fflush(NULL);
    __hermes_exit(status);
}

void _Exit(int status) { __hermes_exit(status); }

void abort(void) {
    fflush(NULL);
    static const char message[] = "abort()\n";
    __hermes_console_write(message, sizeof(message) - 1);
    __hermes_exit(134);
}

void __assert_fail(const char *expression, const char *file, int line, const char *function) {
    fflush(NULL);
    fprintf(stderr, "assertion failed: %s, at %s:%d, in %s\n", expression, file, line, function);
    abort();
}

int abs(int i) { return i < 0 ? -i : i; }
long labs(long i) { return i < 0 ? -i : i; }
long long llabs(long long i) { return i < 0 ? -i : i; }
div_t div(int num, int den) { return (div_t){num / den, num % den}; }
ldiv_t ldiv(long num, long den) { return (ldiv_t){num / den, num % den}; }
lldiv_t lldiv(long long num, long long den) { return (lldiv_t){num / den, num % den}; }

/* The digits of `s` in `base`, as strtoull has them, with how it ended: whether it overflowed and
 * whether it found a minus sign. `end` is where the number stopped, or `s` if there was none. */
static unsigned long long to_integer(const char *s, char **end, int base, int *negative, int *overflow) {
    const char *p = s;
    while (isspace((unsigned char)*p)) {
        p++;
    }
    *negative = 0;
    *overflow = 0;
    if (*p == '-' || *p == '+') {
        *negative = *p == '-';
        p++;
    }
    if ((base == 0 || base == 16) && p[0] == '0' && (p[1] == 'x' || p[1] == 'X') && isxdigit((unsigned char)p[2])) {
        p += 2;
        base = 16;
    } else if (base == 0) {
        base = p[0] == '0' ? 8 : 10;
    }
    if (base < 2 || base > 36) {
        if (end != NULL) {
            *end = (char *)s;
        }
        errno = EINVAL;
        return 0;
    }
    unsigned long long value = 0;
    const char *digits = p;
    for (;; p++) {
        int digit;
        if (isdigit((unsigned char)*p)) {
            digit = *p - '0';
        } else if (isalpha((unsigned char)*p)) {
            digit = tolower((unsigned char)*p) - 'a' + 10;
        } else {
            break;
        }
        if (digit >= base) {
            break;
        }
        if (value > (ULLONG_MAX - (unsigned)digit) / (unsigned)base) {
            *overflow = 1;
        }
        value = value * (unsigned)base + (unsigned)digit;
    }
    if (end != NULL) {
        *end = (char *)(p == digits ? s : p);
    }
    return value;
}

static long long to_signed(const char *s, char **end, int base, long long min, long long max) {
    int negative, overflow;
    unsigned long long magnitude = to_integer(s, end, base, &negative, &overflow);
    unsigned long long limit = negative ? (unsigned long long)(-(min + 1)) + 1 : (unsigned long long)max;
    if (overflow || magnitude > limit) {
        errno = ERANGE;
        return negative ? min : max;
    }
    return negative ? (long long)(0 - magnitude) : (long long)magnitude;
}

static unsigned long long to_unsigned(const char *s, char **end, int base, unsigned long long max) {
    int negative, overflow;
    unsigned long long magnitude = to_integer(s, end, base, &negative, &overflow);
    if (overflow || magnitude > max) {
        errno = ERANGE;
        return max;
    }
    return negative ? 0 - magnitude : magnitude;
}

long strtol(const char *restrict s, char **restrict end, int base) { return (long)to_signed(s, end, base, LONG_MIN, LONG_MAX); }
long long strtoll(const char *restrict s, char **restrict end, int base) { return to_signed(s, end, base, LLONG_MIN, LLONG_MAX); }
unsigned long strtoul(const char *restrict s, char **restrict end, int base) { return (unsigned long)to_unsigned(s, end, base, ULONG_MAX); }
unsigned long long strtoull(const char *restrict s, char **restrict end, int base) { return to_unsigned(s, end, base, ULLONG_MAX); }
intmax_t strtoimax(const char *restrict s, char **restrict end, int base) { return strtoll(s, end, base); }
uintmax_t strtoumax(const char *restrict s, char **restrict end, int base) { return strtoull(s, end, base); }
int atoi(const char *s) { return (int)strtol(s, NULL, 10); }
long atol(const char *s) { return strtol(s, NULL, 10); }
long long atoll(const char *s) { return strtoll(s, NULL, 10); }

/* Decimal only, with an exponent: digits gathered as an integer and scaled once, which is exact for up to
 * 19 significant digits and a power of ten that a double holds exactly, and within an ulp or so beyond. */
double strtod(const char *restrict s, char **restrict end) {
    const char *p = s;
    while (isspace((unsigned char)*p)) {
        p++;
    }
    int negative = 0;
    if (*p == '-' || *p == '+') {
        negative = *p == '-';
        p++;
    }
    if (strncasecmp(p, "inf", 3) == 0) {
        p += strncasecmp(p, "infinity", 8) == 0 ? 8 : 3;
        if (end != NULL) {
            *end = (char *)p;
        }
        return negative ? -__builtin_inf() : __builtin_inf();
    }
    if (strncasecmp(p, "nan", 3) == 0) {
        if (end != NULL) {
            *end = (char *)(p + 3);
        }
        return __builtin_nan("");
    }
    unsigned long long digits = 0;
    int scale = 0, any = 0, kept = 0;
    for (; isdigit((unsigned char)*p); p++, any = 1) {
        if (kept < 19) {
            digits = digits * 10 + (unsigned)(*p - '0');
            kept += digits != 0;
        } else {
            scale++;
        }
    }
    if (*p == '.') {
        for (p++; isdigit((unsigned char)*p); p++, any = 1) {
            if (kept < 19) {
                digits = digits * 10 + (unsigned)(*p - '0');
                kept += digits != 0;
                scale--;
            }
        }
    }
    if (!any) {
        if (end != NULL) {
            *end = (char *)s;
        }
        return 0;
    }
    if (*p == 'e' || *p == 'E') {
        const char *exponent = p + 1;
        int exponent_negative = 0;
        if (*exponent == '-' || *exponent == '+') {
            exponent_negative = *exponent == '-';
            exponent++;
        }
        if (isdigit((unsigned char)*exponent)) {
            int e = 0;
            for (; isdigit((unsigned char)*exponent); exponent++) {
                if (e < 10000) {
                    e = e * 10 + (*exponent - '0');
                }
            }
            scale += exponent_negative ? -e : e;
            p = exponent;
        }
    }
    if (end != NULL) {
        *end = (char *)p;
    }
    double value = (double)digits;
    double power = 1, ten = 10;
    for (int e = scale < 0 ? -scale : scale; e > 0; e >>= 1, ten *= ten) {
        if (e & 1) {
            power *= ten;
        }
    }
    value = scale < 0 ? value / power : value * power;
    if (value == __builtin_inf() || (value == 0 && digits != 0)) {
        errno = ERANGE;
    }
    return negative ? -value : value;
}

float strtof(const char *restrict s, char **restrict end) { return (float)strtod(s, end); }
double atof(const char *s) { return strtod(s, NULL); }

static void swap(unsigned char *a, unsigned char *b, size_t size) {
    while (size-- > 0) {
        unsigned char t = *a;
        *a++ = *b;
        *b++ = t;
    }
}

/* Heapsort: no recursion, so no stack to run out of, and n log n at worst. */
static void sift_down(unsigned char *base, size_t size, size_t root, size_t count, int (*compare)(const void *, const void *)) {
    for (;;) {
        size_t child = 2 * root + 1;
        if (child >= count) {
            return;
        }
        if (child + 1 < count && compare(base + child * size, base + (child + 1) * size) < 0) {
            child++;
        }
        if (compare(base + root * size, base + child * size) >= 0) {
            return;
        }
        swap(base + root * size, base + child * size, size);
        root = child;
    }
}

void qsort(void *base, size_t count, size_t size, int (*compare)(const void *, const void *)) {
    unsigned char *b = base;
    if (count < 2 || size == 0) {
        return;
    }
    for (size_t i = count / 2; i-- > 0;) {
        sift_down(b, size, i, count, compare);
    }
    for (size_t end = count - 1; end > 0; end--) {
        swap(b, b + end * size, size);
        sift_down(b, size, 0, end, compare);
    }
}

void *bsearch(const void *key, const void *base, size_t count, size_t size, int (*compare)(const void *, const void *)) {
    const unsigned char *b = base;
    while (count > 0) {
        const unsigned char *middle = b + (count / 2) * size;
        int order = compare(key, middle);
        if (order == 0) {
            return (void *)middle;
        }
        if (order > 0) {
            b = middle + size;
            count -= count / 2 + 1;
        } else {
            count /= 2;
        }
    }
    return NULL;
}

/* POSIX's example generator, which is what rand_r's callers have often been tested against. */
int rand_r(unsigned int *seed) {
    unsigned int next = *seed;
    int result;
    next = next * 1103515245 + 12345;
    result = (unsigned int)(next / 65536) % 2048;
    next = next * 1103515245 + 12345;
    result <<= 10;
    result ^= (unsigned int)(next / 65536) % 1024;
    next = next * 1103515245 + 12345;
    result <<= 10;
    result ^= (unsigned int)(next / 65536) % 1024;
    *seed = next;
    return result;
}

static unsigned int rand_seed = 1;
int rand(void) { return rand_r(&rand_seed); }
void srand(unsigned int seed) { rand_seed = seed; }

char *getenv(const char *name) {
    (void)name;
    return NULL;
}

int setenv(const char *name, const char *value, int overwrite) {
    (void)name;
    (void)value;
    (void)overwrite;
    errno = ENOMEM;
    return -1;
}

int unsetenv(const char *name) {
    (void)name;
    return 0;
}
