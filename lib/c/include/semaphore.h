#ifndef _SEMAPHORE_H
#define _SEMAPHORE_H

#include <hermes/_cdefs.h>
#include <sys/types.h>
#include <time.h>

/* The kernel's semaphore, kept inside: an unnamed one is as many as there's memory for. Named ones are
 * in a table of CONFIG_POSIX_SEM_NAMED_MAX. */
typedef struct {
    unsigned int __state;
    unsigned int __named;
    _Alignas(8) unsigned long long __k[__HERMES_KSEM_WORDS];
} sem_t;

#define SEM_FAILED ((sem_t *)0)

__HERMES_BEGIN_DECLS

int sem_init(sem_t *sem, int pshared, unsigned int value);
int sem_destroy(sem_t *sem);
int sem_wait(sem_t *sem);
int sem_trywait(sem_t *sem);
int sem_timedwait(sem_t *__restrict sem, const struct timespec *__restrict abstime);
int sem_post(sem_t *sem);
int sem_getvalue(sem_t *__restrict sem, int *__restrict value);
sem_t *sem_open(const char *name, int flags, ...);
int sem_close(sem_t *sem);
int sem_unlink(const char *name);

__HERMES_END_DECLS

#endif
