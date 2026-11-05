/* No include guard: NDEBUG may change between inclusions, as C has it. */
#include <hermes/_cdefs.h>

#undef assert
#ifdef NDEBUG
#define assert(expression) ((void)0)
#else
__HERMES_BEGIN_DECLS
__HERMES_NORETURN void __assert_fail(const char *expression, const char *file, int line, const char *function);
__HERMES_END_DECLS
#define assert(expression) ((expression) ? (void)0 : __assert_fail(#expression, __FILE__, __LINE__, __func__))
#endif

#if !defined(__cplusplus) && !defined(static_assert)
#define static_assert _Static_assert
#endif
