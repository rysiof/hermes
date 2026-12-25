#ifndef _STDLIB_H
#define _STDLIB_H

#include <hermes/_cdefs.h>
#include <stddef.h>

__HERMES_BEGIN_DECLS

#define EXIT_SUCCESS 0
#define EXIT_FAILURE 1
#define RAND_MAX 0x7fffffff
#define MB_CUR_MAX 1

typedef struct {
    int quot;
    int rem;
} div_t;
typedef struct {
    long quot;
    long rem;
} ldiv_t;
typedef struct {
    long long quot;
    long long rem;
} lldiv_t;

/* On the kernel's heap: see lib/c/src/heap.rs. */
void *malloc(size_t size);
void *calloc(size_t count, size_t size);
void *realloc(void *ptr, size_t size);
void *aligned_alloc(size_t alignment, size_t size);
int posix_memalign(void **out, size_t alignment, size_t size);
void free(void *ptr);

/* exit ends the image, after atexit's functions, with success for 0 and failure otherwise. */
__HERMES_NORETURN void exit(int status);
__HERMES_NORETURN void _Exit(int status);
__HERMES_NORETURN void abort(void);
int atexit(void (*function)(void));
/* What C++ registers the destructors of static objects with: as atexit, on the same list, with an argument. */
int __cxa_atexit(void (*function)(void *), void *argument, void *dso);

int atoi(const char *s);
long atol(const char *s);
long long atoll(const char *s);
long strtol(const char *__restrict s, char **__restrict end, int base);
unsigned long strtoul(const char *__restrict s, char **__restrict end, int base);
long long strtoll(const char *__restrict s, char **__restrict end, int base);
unsigned long long strtoull(const char *__restrict s, char **__restrict end, int base);
double strtod(const char *__restrict s, char **__restrict end);
float strtof(const char *__restrict s, char **__restrict end);
double atof(const char *s);

int abs(int i);
long labs(long i);
long long llabs(long long i);
div_t div(int num, int den);
ldiv_t ldiv(long num, long den);
lldiv_t lldiv(long long num, long long den);

void qsort(void *base, size_t count, size_t size, int (*compare)(const void *, const void *));
void *bsearch(const void *key, const void *base, size_t count, size_t size, int (*compare)(const void *, const void *));

int rand(void);
int rand_r(unsigned int *seed);
void srand(unsigned int seed);

/* There's no environment: getenv finds nothing, and setenv refuses. */
char *getenv(const char *name);
int setenv(const char *name, const char *value, int overwrite);
int unsetenv(const char *name);

__HERMES_END_DECLS

#endif
