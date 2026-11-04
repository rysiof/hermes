/* What of POSIX is easier in C: the variadic calls, attributes, which are only data, and the barrier,
 * read-write lock and spin lock, which are built on the mutex and condition variable of lib/c/src. */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "internal.h"

int open(const char *path, int flags, ...) {
    mode_t mode = 0;
    if (flags & O_CREAT) {
        va_list args;
        va_start(args, flags);
        mode = va_arg(args, mode_t);
        va_end(args);
    }
    return __hermes_open(path, flags, mode);
}

int creat(const char *path, mode_t mode) { return __hermes_open(path, O_WRONLY | O_CREAT | O_TRUNC, mode); }

int fcntl(int fd, int command, ...) {
    va_list args;
    va_start(args, command);
    long argument = command == F_SETFL || command == F_SETFD || command == F_DUPFD ? va_arg(args, int) : 0;
    va_end(args);
    return __hermes_fcntl(fd, command, argument);
}

#ifdef CONFIG_POSIX_SEMAPHORES
sem_t *sem_open(const char *name, int flags, ...) {
    mode_t mode = 0;
    unsigned int value = 0;
    if (flags & O_CREAT) {
        va_list args;
        va_start(args, flags);
        mode = va_arg(args, mode_t);
        value = va_arg(args, unsigned int);
        va_end(args);
    }
    return __hermes_sem_open(name, flags, mode, value);
}
#endif

#ifdef CONFIG_POSIX_MESSAGE_PASSING
mqd_t mq_open(const char *name, int flags, ...) {
    mode_t mode = 0;
    const struct mq_attr *attr = NULL;
    if (flags & O_CREAT) {
        va_list args;
        va_start(args, flags);
        mode = va_arg(args, mode_t);
        attr = va_arg(args, const struct mq_attr *);
        va_end(args);
    }
    return __hermes_mq_open(name, flags, mode, attr);
}
#endif

struct __hermes_dir {
    int handle;
    size_t next;
    struct dirent entry;
};

DIR *opendir(const char *path) {
    int handle = __hermes_dir_open(path);
    if (handle < 0) {
        return NULL;
    }
    DIR *dir = malloc(sizeof(DIR));
    if (dir == NULL) {
        __hermes_dir_close(handle);
        errno = ENOMEM;
        return NULL;
    }
    dir->handle = handle;
    dir->next = 0;
    return dir;
}

struct dirent *readdir(DIR *dir) {
    if (__hermes_dir_read(dir->handle, dir->next, &dir->entry) != 0) {
        return NULL;
    }
    dir->next++;
    return &dir->entry;
}

void rewinddir(DIR *dir) { dir->next = 0; }

int closedir(DIR *dir) {
    int result = __hermes_dir_close(dir->handle);
    free(dir);
    return result;
}

#ifdef CONFIG_POSIX_THREADS
/* Attributes: what pthread_create and the rest read, checked as they're set. */
#define ATTR_SET 0x4154
#define DEFAULT_STACK CONFIG_DYNAMIC_THREAD_STACK_SIZE

int pthread_attr_init(pthread_attr_t *attr) {
    *attr = (pthread_attr_t){
        .__initialized = ATTR_SET,
        .__detachstate = PTHREAD_CREATE_JOINABLE,
        .__inheritsched = PTHREAD_INHERIT_SCHED,
        .__policy = SCHED_RR,
        .__stacksize = DEFAULT_STACK,
    };
    return 0;
}

int pthread_attr_destroy(pthread_attr_t *attr) {
    if (attr->__initialized != ATTR_SET) {
        return EINVAL;
    }
    attr->__initialized = 0;
    return 0;
}

#define CHECK_ATTR(attr)                                     \
    do {                                                     \
        if ((attr) == NULL || (attr)->__initialized != ATTR_SET) \
            return EINVAL;                                   \
    } while (0)

int pthread_attr_getdetachstate(const pthread_attr_t *attr, int *state) {
    CHECK_ATTR(attr);
    *state = attr->__detachstate;
    return 0;
}

int pthread_attr_setdetachstate(pthread_attr_t *attr, int state) {
    CHECK_ATTR(attr);
    if (state != PTHREAD_CREATE_JOINABLE && state != PTHREAD_CREATE_DETACHED) {
        return EINVAL;
    }
    attr->__detachstate = state;
    return 0;
}

int pthread_attr_getstacksize(const pthread_attr_t *restrict attr, size_t *restrict size) {
    CHECK_ATTR(attr);
    *size = attr->__stacksize;
    return 0;
}

int pthread_attr_setstacksize(pthread_attr_t *attr, size_t size) {
    CHECK_ATTR(attr);
    if (size < PTHREAD_STACK_MIN) {
        return EINVAL;
    }
    attr->__stacksize = size;
    return 0;
}

/* A stack of the caller's own isn't taken: the kernel's dynamic threads have theirs from the heap. Its
 * size is, and the address is kept for getstack to give back. */
int pthread_attr_getstack(const pthread_attr_t *restrict attr, void **restrict addr, size_t *restrict size) {
    CHECK_ATTR(attr);
    *addr = attr->__stackaddr;
    *size = attr->__stacksize;
    return 0;
}

int pthread_attr_setstack(pthread_attr_t *attr, void *addr, size_t size) {
    CHECK_ATTR(attr);
    if (size < PTHREAD_STACK_MIN) {
        return EINVAL;
    }
    attr->__stackaddr = addr;
    attr->__stacksize = size;
    return 0;
}

int pthread_attr_getguardsize(const pthread_attr_t *restrict attr, size_t *restrict size) {
    CHECK_ATTR(attr);
    *size = attr->__guardsize;
    return 0;
}

int pthread_attr_setguardsize(pthread_attr_t *attr, size_t size) {
    CHECK_ATTR(attr);
    attr->__guardsize = size;
    return 0;
}

int pthread_attr_getinheritsched(const pthread_attr_t *restrict attr, int *restrict inherit) {
    CHECK_ATTR(attr);
    *inherit = attr->__inheritsched;
    return 0;
}

int pthread_attr_setinheritsched(pthread_attr_t *attr, int inherit) {
    CHECK_ATTR(attr);
    if (inherit != PTHREAD_INHERIT_SCHED && inherit != PTHREAD_EXPLICIT_SCHED) {
        return EINVAL;
    }
    attr->__inheritsched = inherit;
    return 0;
}

int pthread_attr_getschedpolicy(const pthread_attr_t *restrict attr, int *restrict policy) {
    CHECK_ATTR(attr);
    *policy = attr->__policy;
    return 0;
}

int pthread_attr_setschedpolicy(pthread_attr_t *attr, int policy) {
    CHECK_ATTR(attr);
    if (policy != SCHED_OTHER && policy != SCHED_FIFO && policy != SCHED_RR) {
        return EINVAL;
    }
    attr->__policy = policy;
    return 0;
}

int pthread_attr_getschedparam(const pthread_attr_t *restrict attr, struct sched_param *restrict param) {
    CHECK_ATTR(attr);
    param->sched_priority = attr->__priority;
    return 0;
}

int pthread_attr_setschedparam(pthread_attr_t *restrict attr, const struct sched_param *restrict param) {
    CHECK_ATTR(attr);
    if (param->sched_priority < sched_get_priority_min(attr->__policy) || param->sched_priority > sched_get_priority_max(attr->__policy)) {
        return EINVAL;
    }
    attr->__priority = param->sched_priority;
    return 0;
}

int pthread_attr_getscope(const pthread_attr_t *restrict attr, int *restrict scope) {
    CHECK_ATTR(attr);
    *scope = attr->__scope;
    return 0;
}

int pthread_attr_setscope(pthread_attr_t *attr, int scope) {
    CHECK_ATTR(attr);
    if (scope == PTHREAD_SCOPE_PROCESS) {
        return ENOTSUP;
    }
    if (scope != PTHREAD_SCOPE_SYSTEM) {
        return EINVAL;
    }
    attr->__scope = scope;
    return 0;
}

static int concurrency;
int pthread_getconcurrency(void) { return concurrency; }

int pthread_setconcurrency(int level) {
    if (level < 0) {
        return EINVAL;
    }
    concurrency = level;
    return 0;
}

int pthread_mutexattr_init(pthread_mutexattr_t *attr) {
    *attr = (pthread_mutexattr_t){.__initialized = ATTR_SET, .__type = PTHREAD_MUTEX_DEFAULT, .__protocol = PTHREAD_PRIO_NONE};
    return 0;
}

int pthread_mutexattr_destroy(pthread_mutexattr_t *attr) {
    CHECK_ATTR(attr);
    attr->__initialized = 0;
    return 0;
}

int pthread_mutexattr_gettype(const pthread_mutexattr_t *restrict attr, int *restrict type) {
    CHECK_ATTR(attr);
    *type = attr->__type;
    return 0;
}

int pthread_mutexattr_settype(pthread_mutexattr_t *attr, int type) {
    CHECK_ATTR(attr);
    if (type != PTHREAD_MUTEX_NORMAL && type != PTHREAD_MUTEX_RECURSIVE && type != PTHREAD_MUTEX_ERRORCHECK) {
        return EINVAL;
    }
    attr->__type = type;
    return 0;
}

int pthread_mutexattr_getprotocol(const pthread_mutexattr_t *restrict attr, int *restrict protocol) {
    CHECK_ATTR(attr);
    *protocol = attr->__protocol;
    return 0;
}

int pthread_mutexattr_setprotocol(pthread_mutexattr_t *attr, int protocol) {
    CHECK_ATTR(attr);
    if (protocol == PTHREAD_PRIO_PROTECT) {
        return ENOTSUP;
    }
    if (protocol != PTHREAD_PRIO_NONE && protocol != PTHREAD_PRIO_INHERIT) {
        return EINVAL;
    }
    attr->__protocol = protocol;
    return 0;
}

int pthread_mutexattr_getpshared(const pthread_mutexattr_t *restrict attr, int *restrict pshared) {
    CHECK_ATTR(attr);
    *pshared = attr->__pshared;
    return 0;
}

/* There's one process, so shared is the same as private, and is allowed. */
int pthread_mutexattr_setpshared(pthread_mutexattr_t *attr, int pshared) {
    CHECK_ATTR(attr);
    if (pshared != PTHREAD_PROCESS_PRIVATE && pshared != PTHREAD_PROCESS_SHARED) {
        return EINVAL;
    }
    attr->__pshared = pshared;
    return 0;
}

int pthread_condattr_init(pthread_condattr_t *attr) {
    *attr = (pthread_condattr_t){.__initialized = ATTR_SET, .__clock = CLOCK_REALTIME};
    return 0;
}

int pthread_condattr_destroy(pthread_condattr_t *attr) {
    CHECK_ATTR(attr);
    attr->__initialized = 0;
    return 0;
}

int pthread_condattr_getclock(const pthread_condattr_t *restrict attr, clockid_t *restrict clock) {
    CHECK_ATTR(attr);
    *clock = attr->__clock;
    return 0;
}

int pthread_condattr_setclock(pthread_condattr_t *attr, clockid_t clock) {
    CHECK_ATTR(attr);
    if (clock != CLOCK_REALTIME && clock != CLOCK_MONOTONIC) {
        return EINVAL;
    }
    attr->__clock = clock;
    return 0;
}

int pthread_condattr_getpshared(const pthread_condattr_t *restrict attr, int *restrict pshared) {
    CHECK_ATTR(attr);
    *pshared = attr->__pshared;
    return 0;
}

int pthread_condattr_setpshared(pthread_condattr_t *attr, int pshared) {
    CHECK_ATTR(attr);
    if (pshared != PTHREAD_PROCESS_PRIVATE && pshared != PTHREAD_PROCESS_SHARED) {
        return EINVAL;
    }
    attr->__pshared = pshared;
    return 0;
}

int pthread_barrierattr_init(pthread_barrierattr_t *attr) {
    *attr = (pthread_barrierattr_t){.__initialized = ATTR_SET};
    return 0;
}

int pthread_barrierattr_destroy(pthread_barrierattr_t *attr) {
    CHECK_ATTR(attr);
    attr->__initialized = 0;
    return 0;
}

int pthread_barrierattr_getpshared(const pthread_barrierattr_t *restrict attr, int *restrict pshared) {
    CHECK_ATTR(attr);
    *pshared = attr->__pshared;
    return 0;
}

int pthread_barrierattr_setpshared(pthread_barrierattr_t *attr, int pshared) {
    CHECK_ATTR(attr);
    if (pshared != PTHREAD_PROCESS_PRIVATE && pshared != PTHREAD_PROCESS_SHARED) {
        return EINVAL;
    }
    attr->__pshared = pshared;
    return 0;
}

int pthread_rwlockattr_init(pthread_rwlockattr_t *attr) {
    *attr = (pthread_rwlockattr_t){.__initialized = ATTR_SET};
    return 0;
}

int pthread_rwlockattr_destroy(pthread_rwlockattr_t *attr) {
    CHECK_ATTR(attr);
    attr->__initialized = 0;
    return 0;
}

int pthread_rwlockattr_getpshared(const pthread_rwlockattr_t *restrict attr, int *restrict pshared) {
    CHECK_ATTR(attr);
    *pshared = attr->__pshared;
    return 0;
}

int pthread_rwlockattr_setpshared(pthread_rwlockattr_t *attr, int pshared) {
    CHECK_ATTR(attr);
    if (pshared != PTHREAD_PROCESS_PRIVATE && pshared != PTHREAD_PROCESS_SHARED) {
        return EINVAL;
    }
    attr->__pshared = pshared;
    return 0;
}

/* A barrier: the last of `count` to arrive starts the next cycle and wakes the rest. */
#define OBJECT_SET 0x4f42

int pthread_barrier_init(pthread_barrier_t *restrict barrier, const pthread_barrierattr_t *restrict attr, unsigned int count) {
    if (count == 0 || (attr != NULL && attr->__initialized != ATTR_SET)) {
        return EINVAL;
    }
    memset(barrier, 0, sizeof(*barrier));
    int error = pthread_mutex_init(&barrier->__mutex, NULL);
    if (error == 0) {
        error = pthread_cond_init(&barrier->__cond, NULL);
    }
    if (error != 0) {
        return error;
    }
    barrier->__count = count;
    barrier->__initialized = OBJECT_SET;
    return 0;
}

int pthread_barrier_destroy(pthread_barrier_t *barrier) {
    if (barrier->__initialized != OBJECT_SET) {
        return EINVAL;
    }
    pthread_mutex_lock(&barrier->__mutex);
    int busy = barrier->__waiting > 0;
    pthread_mutex_unlock(&barrier->__mutex);
    if (busy) {
        return EBUSY;
    }
    barrier->__initialized = 0;
    pthread_cond_destroy(&barrier->__cond);
    return pthread_mutex_destroy(&barrier->__mutex);
}

int pthread_barrier_wait(pthread_barrier_t *barrier) {
    if (barrier->__initialized != OBJECT_SET) {
        return EINVAL;
    }
    pthread_mutex_lock(&barrier->__mutex);
    unsigned int cycle = barrier->__cycle;
    if (++barrier->__waiting == barrier->__count) {
        barrier->__waiting = 0;
        barrier->__cycle++;
        pthread_cond_broadcast(&barrier->__cond);
        pthread_mutex_unlock(&barrier->__mutex);
        return PTHREAD_BARRIER_SERIAL_THREAD;
    }
    while (cycle == barrier->__cycle) {
        pthread_cond_wait(&barrier->__cond, &barrier->__mutex);
    }
    pthread_mutex_unlock(&barrier->__mutex);
    return 0;
}

/* A read-write lock, by POSIX's Thread Execution Scheduling: whoever's waiting wakes most urgent first, as
 * they all wait on one condition variable, and a reader waits while a writer of its own priority or more is
 * waiting, so equal priorities go to writers first and readers can't starve a writer of their priority. */
int pthread_rwlock_init(pthread_rwlock_t *restrict lock, const pthread_rwlockattr_t *restrict attr) {
    if (attr != NULL && attr->__initialized != ATTR_SET) {
        return EINVAL;
    }
    memset(lock, 0, sizeof(*lock));
    lock->__initialized = OBJECT_SET;
    return 0;
}

/* A statically initialized one is all zeroes, which is a lock nobody has. */
static int rwlock_check(pthread_rwlock_t *lock) {
    return lock->__initialized == OBJECT_SET || lock->__initialized == 0 ? 0 : EINVAL;
}

int pthread_rwlock_destroy(pthread_rwlock_t *lock) {
    if (rwlock_check(lock) != 0) {
        return EINVAL;
    }
    pthread_mutex_lock(&lock->__mutex);
    int busy = lock->__readers != 0 || lock->__writer != 0 || lock->__writers_waiting != 0;
    pthread_mutex_unlock(&lock->__mutex);
    if (busy) {
        return EBUSY;
    }
    lock->__initialized = -1;
    return 0;
}

static int my_priority(void) {
    int policy;
    struct sched_param param;
    pthread_getschedparam(pthread_self(), &policy, &param);
    return param.sched_priority;
}

#define WRITER_SLOTS (int)(sizeof(((pthread_rwlock_t *)0)->__writer_priorities) / sizeof(int))

/* Whether a writer of `priority` or more is waiting. More waiting than there are slots for counts as yes. */
static int writer_waiting_at(pthread_rwlock_t *lock, int priority) {
    int kept = 0;
    for (int i = 0; i < WRITER_SLOTS; i++) {
        if (lock->__writer_priorities[i] != 0) {
            kept++;
            if (lock->__writer_priorities[i] - 1 >= priority) {
                return 1;
            }
        }
    }
    return lock->__writers_waiting > kept;
}

static int wait_changed(pthread_rwlock_t *lock, const struct timespec *abstime) {
    return abstime ? pthread_cond_timedwait(&lock->__changed, &lock->__mutex, abstime) : pthread_cond_wait(&lock->__changed, &lock->__mutex);
}

static int rwlock_rd(pthread_rwlock_t *lock, int wait, const struct timespec *abstime) {
    if (rwlock_check(lock) != 0) {
        return EINVAL;
    }
    int priority = my_priority();
    pthread_mutex_lock(&lock->__mutex);
    if (lock->__writer == pthread_self()) {
        pthread_mutex_unlock(&lock->__mutex);
        return EDEADLK;
    }
    int error = 0;
    while (lock->__writer != 0 || writer_waiting_at(lock, priority)) {
        if (!wait) {
            error = EBUSY;
            break;
        }
        error = wait_changed(lock, abstime);
        if (error != 0) {
            break;
        }
    }
    if (error == 0) {
        lock->__readers++;
    }
    pthread_mutex_unlock(&lock->__mutex);
    return error;
}

static int rwlock_wr(pthread_rwlock_t *lock, int wait, const struct timespec *abstime) {
    if (rwlock_check(lock) != 0) {
        return EINVAL;
    }
    int priority = my_priority();
    pthread_mutex_lock(&lock->__mutex);
    if (lock->__writer == pthread_self()) {
        pthread_mutex_unlock(&lock->__mutex);
        return EDEADLK;
    }
    int error = 0, slot = -1;
    if (lock->__writer != 0 || lock->__readers > 0) {
        if (!wait) {
            pthread_mutex_unlock(&lock->__mutex);
            return EBUSY;
        }
        lock->__writers_waiting++;
        for (int i = 0; i < WRITER_SLOTS && slot < 0; i++) {
            if (lock->__writer_priorities[i] == 0) {
                slot = i;
                lock->__writer_priorities[i] = priority + 1;
            }
        }
        while (lock->__writer != 0 || lock->__readers > 0) {
            error = wait_changed(lock, abstime);
            if (error != 0) {
                break;
            }
        }
        lock->__writers_waiting--;
        if (slot >= 0) {
            lock->__writer_priorities[slot] = 0;
        }
        /* Readers this one was keeping out may go now. */
        pthread_cond_broadcast(&lock->__changed);
    }
    if (error == 0) {
        lock->__writer = pthread_self();
    }
    pthread_mutex_unlock(&lock->__mutex);
    return error;
}

int pthread_rwlock_rdlock(pthread_rwlock_t *lock) { return rwlock_rd(lock, 1, NULL); }
int pthread_rwlock_tryrdlock(pthread_rwlock_t *lock) { return rwlock_rd(lock, 0, NULL); }
int pthread_rwlock_timedrdlock(pthread_rwlock_t *restrict lock, const struct timespec *restrict abstime) { return rwlock_rd(lock, 1, abstime); }
int pthread_rwlock_wrlock(pthread_rwlock_t *lock) { return rwlock_wr(lock, 1, NULL); }
int pthread_rwlock_trywrlock(pthread_rwlock_t *lock) { return rwlock_wr(lock, 0, NULL); }
int pthread_rwlock_timedwrlock(pthread_rwlock_t *restrict lock, const struct timespec *restrict abstime) { return rwlock_wr(lock, 1, abstime); }

int pthread_rwlock_unlock(pthread_rwlock_t *lock) {
    if (rwlock_check(lock) != 0) {
        return EINVAL;
    }
    pthread_mutex_lock(&lock->__mutex);
    int error = 0;
    if (lock->__writer == pthread_self()) {
        lock->__writer = 0;
    } else if (lock->__readers > 0) {
        lock->__readers--;
    } else {
        error = EPERM;
    }
    if (error == 0 && lock->__readers == 0) {
        pthread_cond_broadcast(&lock->__changed);
    }
    pthread_mutex_unlock(&lock->__mutex);
    return error;
}

/* A spin lock as a mutex: nothing here spins, but what it protects is protected the same. */
int pthread_spin_init(pthread_spinlock_t *lock, int pshared) {
    if (pshared != PTHREAD_PROCESS_PRIVATE && pshared != PTHREAD_PROCESS_SHARED) {
        return EINVAL;
    }
    memset(lock, 0, sizeof(*lock));
    pthread_mutexattr_t attr;
    pthread_mutexattr_init(&attr);
    pthread_mutexattr_settype(&attr, PTHREAD_MUTEX_ERRORCHECK);
    int error = pthread_mutex_init(&lock->__mutex, &attr);
    if (error == 0) {
        lock->__initialized = OBJECT_SET;
    }
    return error;
}

int pthread_spin_destroy(pthread_spinlock_t *lock) {
    if (lock->__initialized != OBJECT_SET) {
        return EINVAL;
    }
    int error = pthread_mutex_destroy(&lock->__mutex);
    if (error == 0) {
        lock->__initialized = 0;
    }
    return error;
}

int pthread_spin_lock(pthread_spinlock_t *lock) {
    return lock->__initialized == OBJECT_SET ? pthread_mutex_lock(&lock->__mutex) : EINVAL;
}

int pthread_spin_trylock(pthread_spinlock_t *lock) {
    return lock->__initialized == OBJECT_SET ? pthread_mutex_trylock(&lock->__mutex) : EINVAL;
}

int pthread_spin_unlock(pthread_spinlock_t *lock) {
    return lock->__initialized == OBJECT_SET ? pthread_mutex_unlock(&lock->__mutex) : EINVAL;
}
#endif
