/* clang's <stdarg.h>, with one change on x86_64.
 *
 * x86_64 here has no SSE: Rust's x86_64-unknown-none passes floating point in general registers, as LLVM's
 * soft-float does, and C is compiled the same way to agree with it. A call does that with a double, but
 * clang's own va_arg still looks for one where SSE registers would have been saved, which nothing saved.
 * So on x86_64, va_arg of a double or long double reads the next general register's or stack slot's 64 bits
 * instead, which is where the caller put them. A struct holding a double still goes wrong through `...`. */
#if __has_include_next(<stdarg.h>)
#include_next <stdarg.h>
#endif

#if defined(__x86_64__) && !defined(__SSE__) && !defined(__cplusplus)
#ifndef HERMES_STDARG_DOUBLE
#define HERMES_STDARG_DOUBLE
static inline double __hermes_va_double(unsigned long long bits) {
    union {
        unsigned long long u;
        double d;
    } value = {bits};
    return value.d;
}
#endif
#undef va_arg
#define va_arg(ap, type)                                                                  \
    _Generic((type){0},                                                                   \
        double: __hermes_va_double(__builtin_va_arg(ap, unsigned long long)),             \
        long double: (long double)__hermes_va_double(__builtin_va_arg(ap, unsigned long long)), \
        default: __builtin_va_arg(ap, type))
#endif
