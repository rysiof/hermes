#ifndef _SYS_EVENTFD_H
#define _SYS_EVENTFD_H

#include <hermes/_cdefs.h>
#include <stdint.h>

/* A counter on a file descriptor: CONFIG_ZVFS_EVENTFD. A read takes it all, or with EFD_SEMAPHORE one,
 * waiting for it not to be zero unless EFD_NONBLOCK; a write adds to it. Each is eight bytes. */
#define EFD_SEMAPHORE 1
#define EFD_NONBLOCK 04000
#define EFD_CLOEXEC 02000000

typedef uint64_t eventfd_t;

__HERMES_BEGIN_DECLS

int eventfd(unsigned int initval, int flags);
int eventfd_read(int fd, eventfd_t *value);
int eventfd_write(int fd, eventfd_t value);

__HERMES_END_DECLS

#endif
