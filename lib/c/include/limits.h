/* <limits.h>: clang's own, for C's limits, and what POSIX adds. Whichever of the two comes first on the
 * include path includes the other. */
#ifndef _HERMES_LIMITS_H
#define _HERMES_LIMITS_H

#if __has_include_next(<limits.h>)
#include_next <limits.h>
#endif

#include <hermes/_cdefs.h>

#define PATH_MAX 256
#define NAME_MAX 255
#define PIPE_BUF 512
#define IOV_MAX 16
#define SSIZE_MAX __LONG_MAX__
#define PTHREAD_STACK_MIN 1024
#define PTHREAD_DESTRUCTOR_ITERATIONS 4
#ifdef CONFIG_POSIX_THREAD_KEYS_MAX
#define PTHREAD_KEYS_MAX CONFIG_POSIX_THREAD_KEYS_MAX
#endif
#define PTHREAD_THREADS_MAX CONFIG_MAX_THREADS
#ifdef CONFIG_POSIX_TIMER_MAX
#define TIMER_MAX CONFIG_POSIX_TIMER_MAX
#endif
#ifdef CONFIG_POSIX_MQ_OPEN_MAX
#define MQ_OPEN_MAX CONFIG_POSIX_MQ_OPEN_MAX
#endif
#define MQ_PRIO_MAX 32
#define SEM_VALUE_MAX 0x7fffffff
#define SEM_NSEMS_MAX 256
#ifdef CONFIG_POSIX_OPEN_MAX
#define OPEN_MAX CONFIG_POSIX_OPEN_MAX
#endif
#define DELAYTIMER_MAX 0x7fffffff
#define _POSIX_TIMER_MAX 32
#define _POSIX_SEM_VALUE_MAX 32767

#endif
