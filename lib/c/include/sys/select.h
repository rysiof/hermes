#ifndef _SYS_SELECT_H
#define _SYS_SELECT_H

#include <hermes/_cdefs.h>
#include <sys/time.h>
#include <sys/types.h>

/* select(), over poll(): CONFIG_ZVFS_SELECT, as Zephyr's zsock_select. */
#define FD_SETSIZE 256
#define __HERMES_FD_BITS (8 * (int)sizeof(unsigned long))

typedef struct {
    unsigned long fds_bits[FD_SETSIZE / (8 * sizeof(unsigned long))];
} fd_set;

#define FD_ZERO(set) __builtin_memset((set), 0, sizeof(fd_set))
#define FD_SET(fd, set) ((set)->fds_bits[(fd) / __HERMES_FD_BITS] |= 1UL << ((fd) % __HERMES_FD_BITS))
#define FD_CLR(fd, set) ((set)->fds_bits[(fd) / __HERMES_FD_BITS] &= ~(1UL << ((fd) % __HERMES_FD_BITS)))
#define FD_ISSET(fd, set) (((set)->fds_bits[(fd) / __HERMES_FD_BITS] >> ((fd) % __HERMES_FD_BITS)) & 1UL)

__HERMES_BEGIN_DECLS

int select(int count, fd_set *__restrict read, fd_set *__restrict write, fd_set *__restrict except,
           struct timeval *__restrict timeout);

__HERMES_END_DECLS

#endif
