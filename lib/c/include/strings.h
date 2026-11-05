#ifndef _STRINGS_H
#define _STRINGS_H

#include <hermes/_cdefs.h>
#include <stddef.h>

__HERMES_BEGIN_DECLS

int strcasecmp(const char *a, const char *b);
int strncasecmp(const char *a, const char *b, size_t n);
int ffs(int i);
#define bzero(s, n) ((void)__builtin_memset((s), 0, (n)))
#define bcopy(src, dest, n) ((void)__builtin_memmove((dest), (src), (n)))

__HERMES_END_DECLS

#endif
