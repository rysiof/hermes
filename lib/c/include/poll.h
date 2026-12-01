#ifndef _POLL_H
#define _POLL_H

#include <hermes/_cdefs.h>

/* poll() on descriptors: sockets by their readiness, files and the console's output always ready.
 * CONFIG_ZVFS_POLL, as Zephyr's zsock_poll. */
typedef unsigned long nfds_t;

struct pollfd {
    int fd;
    short events;
    short revents;
};

#define POLLIN 0x1
#define POLLPRI 0x2
#define POLLOUT 0x4
#define POLLERR 0x8
#define POLLHUP 0x10
#define POLLNVAL 0x20
#define POLLRDNORM POLLIN
#define POLLWRNORM POLLOUT

__HERMES_BEGIN_DECLS

int poll(struct pollfd *fds, nfds_t count, int timeout_ms);

__HERMES_END_DECLS

#endif
