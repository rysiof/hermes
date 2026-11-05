/* Not signals, which aren't here: only what timers and message queues take to say how to notify, and
 * the numbers, for code that names them. Nothing raises, catches or blocks a signal. */
#ifndef _SIGNAL_H
#define _SIGNAL_H

#include <hermes/_cdefs.h>
#include <sys/types.h>
#include <time.h>

#define SIGHUP 1
#define SIGINT 2
#define SIGQUIT 3
#define SIGILL 4
#define SIGABRT 6
#define SIGFPE 8
#define SIGKILL 9
#define SIGUSR1 10
#define SIGSEGV 11
#define SIGUSR2 12
#define SIGPIPE 13
#define SIGALRM 14
#define SIGTERM 15
#define SIGRTMIN 34
#define SIGRTMAX 64

/* Linux's values. Only SIGEV_NONE and SIGEV_THREAD are taken: SIGEV_SIGNAL is refused, with ENOTSUP. */
#define SIGEV_SIGNAL 0
#define SIGEV_NONE 1
#define SIGEV_THREAD 2

union sigval {
    int sival_int;
    void *sival_ptr;
};

struct sigevent {
    int sigev_notify;
    int sigev_signo;
    union sigval sigev_value;
    void (*sigev_notify_function)(union sigval);
    pthread_attr_t *sigev_notify_attributes;
};

#endif
