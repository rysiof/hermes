#ifndef _SYS_UTSNAME_H
#define _SYS_UTSNAME_H

#include <hermes/_cdefs.h>

#define _UTSNAME_LENGTH 65

struct utsname {
    char sysname[_UTSNAME_LENGTH];
    char nodename[_UTSNAME_LENGTH];
    char release[_UTSNAME_LENGTH];
    char version[_UTSNAME_LENGTH];
    char machine[_UTSNAME_LENGTH];
};

__HERMES_BEGIN_DECLS

/* With CONFIG_POSIX_API. */
int uname(struct utsname *name);

__HERMES_END_DECLS

#endif
