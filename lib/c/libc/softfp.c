/* A runtime function clang calls that Rust's compiler_builtins hasn't got on every target here: binary128's
 * long double to double, which printf's %Lf takes on RV32E, whose `core` is built from source without f128.
 * Elsewhere, long double is double (MIPS, 32-bit Arm, x86_64 by -mlong-double-64), the x87's (x86), or
 * compiler_builtins has it (RV32 and RV64, AArch64). */
#include <stdint.h>

#if defined(__riscv) && defined(__riscv_32e)
double __trunctfdf2(long double value);

double __trunctfdf2(long double value) {
    union {
        long double q;
        uint64_t w[2];
    } in = {.q = value};
    uint64_t hi = in.w[1], lo = in.w[0];
    uint64_t sign = hi >> 63;
    int exponent = (int)((hi >> 48) & 0x7fff);
    uint64_t top = hi & 0xffffffffffffULL;
    union {
        double d;
        uint64_t u;
    } out;
    if (exponent == 0x7fff) {
        /* Infinity, or a NaN, kept quiet, with what of its payload fits. */
        uint64_t payload = (top << 4) | (lo >> 60);
        out.u = sign << 63 | 0x7ffULL << 52 | (top | lo ? payload | 1ULL << 51 : 0);
        return out.d;
    }
    /* 52 bits of the significand, and the 60 below them for rounding, with any lower bits sticky. */
    uint64_t significand = (top << 4) | (lo >> 60);
    uint64_t rest = lo << 4;
    int biased = exponent - 16383 + 1023;
    if (exponent == 0 && top == 0 && lo == 0) {
        out.u = sign << 63;
        return out.d;
    }
    if (biased >= 0x7ff) {
        out.u = sign << 63 | 0x7ffULL << 52;
        return out.d;
    }
    if (biased <= 0) {
        /* A double's subnormal, or nothing: the implicit bit comes in, and it all moves down. */
        int shift = 1 - biased;
        if (shift > 53) {
            out.u = sign << 63;
            return out.d;
        }
        significand |= 1ULL << 52;
        uint64_t lost = significand & ((1ULL << shift) - 1);
        significand >>= shift;
        rest = (lost << (64 - shift)) | (rest != 0);
        biased = 0;
    }
    uint64_t half = 1ULL << 63;
    if (rest > half || (rest == half && (significand & 1))) {
        significand++;
        if (significand >> 52 && biased == 0) {
            biased = 1;
            significand &= (1ULL << 52) - 1;
        } else if (significand >> 52) {
            significand = 0;
            biased++;
        }
    }
    out.u = sign << 63 | (uint64_t)biased << 52 | (significand & ((1ULL << 52) - 1));
    return out.d;
}
#endif
