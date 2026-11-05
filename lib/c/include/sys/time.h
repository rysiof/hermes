#ifndef _SYS_TIME_H
#define _SYS_TIME_H

#include <hermes/_cdefs.h>
#include <sys/types.h>
#include <time.h>

struct timeval {
    time_t tv_sec;
    suseconds_t tv_usec;
};

struct timezone {
    int tz_minuteswest;
    int tz_dsttime;
};

__HERMES_BEGIN_DECLS

int gettimeofday(struct timeval *__restrict out, void *__restrict zone);

__HERMES_END_DECLS

#endif
