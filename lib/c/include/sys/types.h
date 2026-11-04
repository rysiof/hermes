#ifndef _SYS_TYPES_H
#define _SYS_TYPES_H

#include <hermes/_cdefs.h>
#include <stddef.h>
#include <stdint.h>

typedef long ssize_t;
typedef long off_t;
typedef int pid_t;
typedef unsigned int uid_t;
typedef unsigned int gid_t;
typedef unsigned int mode_t;
typedef unsigned long dev_t;
typedef unsigned long ino_t;
typedef unsigned int nlink_t;
typedef long blksize_t;
typedef long blkcnt_t;
/* 64 bits everywhere, so 32-bit boards see past 2038. */
typedef long long time_t;
typedef long suseconds_t;
typedef unsigned long useconds_t;
typedef long clock_t;
typedef int clockid_t;
/* An index into the C library's table of timers. */
typedef int timer_t;

/* A thread, by its slot in the kernel's table and how many threads that slot has had: one that's gone
 * is told apart from the next to have its slot. */
typedef unsigned int pthread_t;

/* Mutexes, condition variables and semaphores hold their kernel object, so there's no limit on how many
 * there are. A zeroed one, which the static initializers are, is set up at its first use. */
typedef struct {
    unsigned int __state;
    int __type;
    _Alignas(8) unsigned long long __k[__HERMES_KMUTEX_WORDS];
} pthread_mutex_t;

typedef struct {
    unsigned int __state;
    int __clock;
    _Alignas(8) unsigned long long __k[__HERMES_KCONDVAR_WORDS];
} pthread_cond_t;

typedef struct {
    int __initialized;
    int __type;
    int __protocol;
    int __pshared;
} pthread_mutexattr_t;

typedef struct {
    int __initialized;
    int __clock;
    int __pshared;
} pthread_condattr_t;

typedef struct {
    int __initialized;
    int __detachstate;
    int __inheritsched;
    int __policy;
    int __priority;
    int __scope;
    void *__stackaddr;
    size_t __stacksize;
    size_t __guardsize;
} pthread_attr_t;

typedef unsigned int pthread_key_t;

typedef struct {
    volatile int __state;
} pthread_once_t;

/* A barrier and a read-write lock, built on the mutex and condition variable above. */
typedef struct {
    pthread_mutex_t __mutex;
    pthread_cond_t __cond;
    unsigned int __count;
    unsigned int __waiting;
    unsigned int __cycle;
    int __initialized;
} pthread_barrier_t;

typedef struct {
    int __initialized;
    int __pshared;
} pthread_barrierattr_t;

/* Waiters, readers and writers alike, wait on one condition variable, so that they're woken most urgent
 * first; a reader waits while a writer of its priority or more is waiting, as POSIX's Thread Execution
 * Scheduling has it, and the priorities of up to 8 waiting writers are kept for that. */
typedef struct {
    pthread_mutex_t __mutex;
    pthread_cond_t __changed;
    int __readers;
    int __writers_waiting;
    pthread_t __writer;
    int __initialized;
    int __writer_priorities[8];
} pthread_rwlock_t;

typedef struct {
    int __initialized;
    int __pshared;
} pthread_rwlockattr_t;

typedef struct {
    pthread_mutex_t __mutex;
    int __initialized;
} pthread_spinlock_t;

#endif
