#ifndef _MQUEUE_H
#define _MQUEUE_H

#include <hermes/_cdefs.h>
#include <signal.h>
#include <sys/types.h>
#include <time.h>

/* A descriptor: an index into a table of CONFIG_POSIX_MQ_OPEN_MAX, each open queue's, with its own
 * flags. A queue's messages are on the heap, highest priority first, and in order within a priority. */
typedef int mqd_t;

struct mq_attr {
    long mq_flags;
    long mq_maxmsg;
    long mq_msgsize;
    long mq_curmsgs;
};

__HERMES_BEGIN_DECLS

mqd_t mq_open(const char *name, int flags, ...);
int mq_close(mqd_t queue);
int mq_unlink(const char *name);
int mq_send(mqd_t queue, const char *message, size_t length, unsigned int priority);
int mq_timedsend(mqd_t queue, const char *message, size_t length, unsigned int priority, const struct timespec *abstime);
ssize_t mq_receive(mqd_t queue, char *buffer, size_t length, unsigned int *priority);
ssize_t mq_timedreceive(mqd_t queue, char *__restrict buffer, size_t length, unsigned int *__restrict priority, const struct timespec *__restrict abstime);
int mq_getattr(mqd_t queue, struct mq_attr *attr);
int mq_setattr(mqd_t queue, const struct mq_attr *__restrict attr, struct mq_attr *__restrict old);

__HERMES_END_DECLS

#endif
