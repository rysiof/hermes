/* What every header of Hermes' C library starts with. Not for applications to include. */
#ifndef HERMES__CDEFS_H
#define HERMES__CDEFS_H

#include <hermes/autoconf.h>

#ifdef __cplusplus
#define __HERMES_BEGIN_DECLS extern "C" {
#define __HERMES_END_DECLS }
#else
#define __HERMES_BEGIN_DECLS
#define __HERMES_END_DECLS
#endif

#define __HERMES_NORETURN __attribute__((__noreturn__))
#define __HERMES_PRINTF(format, first) __attribute__((__format__(__printf__, format, first)))

/* Room for a kernel object kept inside a C one, as pthread_mutex_t keeps a kernel mutex: the most any
 * configuration's needs, in 8-byte words. The Rust side refuses to compile if one doesn't fit, and checks
 * at start that the C types are the size it thinks. */
#define __HERMES_KMUTEX_WORDS 6
#define __HERMES_KCONDVAR_WORDS 2
#define __HERMES_KSEM_WORDS 4

#endif
