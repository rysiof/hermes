#ifndef _TIME_H
#define _TIME_H

#include <hermes/_cdefs.h>
#include <stddef.h>
#include <sys/types.h>

#define CLOCKS_PER_SEC 1000000L

/* CLOCK_MONOTONIC is time since boot, on the system timer's counter. CLOCK_REALTIME is that plus an
 * offset, which clock_settime moves, and which starts from the board's RTC, rtc0, if it has one, or else
 * from the Unix epoch at boot. */
#define CLOCK_REALTIME 0
#define CLOCK_MONOTONIC 1
#define CLOCK_PROCESS_CPUTIME_ID 2
#define CLOCK_THREAD_CPUTIME_ID 3
#define CLOCK_BOOTTIME 7
#define TIMER_ABSTIME 1

struct timespec {
    time_t tv_sec;
    long tv_nsec;
};

struct itimerspec {
    struct timespec it_interval;
    struct timespec it_value;
};

struct tm {
    int tm_sec;
    int tm_min;
    int tm_hour;
    int tm_mday;
    int tm_mon;
    int tm_year;
    int tm_wday;
    int tm_yday;
    int tm_isdst;
};

struct sigevent;

__HERMES_BEGIN_DECLS

int clock_gettime(clockid_t clock, struct timespec *out);
int clock_settime(clockid_t clock, const struct timespec *to);
int clock_getres(clockid_t clock, struct timespec *out);
int nanosleep(const struct timespec *duration, struct timespec *remaining);
int clock_nanosleep(clockid_t clock, int flags, const struct timespec *time, struct timespec *remaining);
time_t time(time_t *out);
clock_t clock(void);
double difftime(time_t end, time_t start);

int timer_create(clockid_t clock, struct sigevent *__restrict event, timer_t *__restrict out);
int timer_delete(timer_t timer);
int timer_settime(timer_t timer, int flags, const struct itimerspec *__restrict value, struct itimerspec *__restrict old);
int timer_gettime(timer_t timer, struct itimerspec *value);
int timer_getoverrun(timer_t timer);

/* UTC only: there are no time zones. */
struct tm *gmtime(const time_t *t);
struct tm *gmtime_r(const time_t *__restrict t, struct tm *__restrict out);
struct tm *localtime(const time_t *t);
struct tm *localtime_r(const time_t *__restrict t, struct tm *__restrict out);
time_t mktime(struct tm *tm);
time_t timegm(struct tm *tm);
size_t strftime(char *__restrict out, size_t size, const char *__restrict format, const struct tm *__restrict tm);
char *asctime(const struct tm *tm);
char *asctime_r(const struct tm *__restrict tm, char *__restrict out);
char *ctime(const time_t *t);
char *ctime_r(const time_t *t, char *out);

__HERMES_END_DECLS

#endif
