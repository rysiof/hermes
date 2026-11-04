#ifndef _SCHED_H
#define _SCHED_H

#include <hermes/_cdefs.h>
#include <sys/types.h>
#include <time.h>

/* Every policy is the kernel's one scheduler: fixed priorities, and time slices between equals. They
 * differ only in what they're called. POSIX's priorities count up, the kernel's down, so a POSIX
 * priority p is the kernel's NUM_PRIORITIES - 2 - p, from the idle thread's down to 0. */
#define SCHED_OTHER 0
#define SCHED_FIFO 1
#define SCHED_RR 2

struct sched_param {
    int sched_priority;
};

__HERMES_BEGIN_DECLS

int sched_yield(void);
int sched_get_priority_max(int policy);
int sched_get_priority_min(int policy);
int sched_rr_get_interval(pid_t pid, struct timespec *interval);

__HERMES_END_DECLS

#endif
