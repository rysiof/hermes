/* C11's threads, over the pthreads, as Zephyr's COMMON_LIBC_THRD is: each pthread error turned into one of
 * C11's few results. */
#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <threads.h>
#include <time.h>

#ifdef CONFIG_COMMON_LIBC_THRD

static int result(int error) {
    switch (error) {
    case 0:
        return thrd_success;
    case ENOMEM:
    case EAGAIN:
        return thrd_nomem;
    case ETIMEDOUT:
        return thrd_timedout;
    case EBUSY:
        return thrd_busy;
    default:
        return thrd_error;
    }
}

struct start {
    thrd_start_t func;
    void *arg;
};

static void *trampoline(void *start) {
    struct start what = *(struct start *)start;
    free(start);
    return (void *)(intptr_t)what.func(what.arg);
}

int thrd_create(thrd_t *thr, thrd_start_t func, void *arg) {
    struct start *start = malloc(sizeof(*start));
    if (start == NULL) {
        return thrd_nomem;
    }
    start->func = func;
    start->arg = arg;
    int error = pthread_create(thr, NULL, trampoline, start);
    if (error != 0) {
        free(start);
    }
    return result(error);
}

int thrd_equal(thrd_t lhs, thrd_t rhs) { return pthread_equal(lhs, rhs); }

thrd_t thrd_current(void) { return pthread_self(); }

/* 0 on sleeping the whole time, -1 if a signal ended it, which nothing here sends, and less than -1 on any
 * other failure, as C11 says. */
int thrd_sleep(const struct timespec *duration, struct timespec *remaining) {
    if (nanosleep(duration, remaining) == 0) {
        return 0;
    }
    return errno == EINTR ? -1 : -2;
}

void thrd_yield(void) { sched_yield(); }

_Noreturn void thrd_exit(int res) { pthread_exit((void *)(intptr_t)res); }

int thrd_detach(thrd_t thr) { return result(pthread_detach(thr)); }

int thrd_join(thrd_t thr, int *res) {
    void *value;
    int error = pthread_join(thr, &value);
    if (error == 0 && res != NULL) {
        *res = (int)(intptr_t)value;
    }
    return result(error);
}

int mtx_init(mtx_t *mutex, int type) {
    pthread_mutexattr_t attr;
    pthread_mutexattr_init(&attr);
    pthread_mutexattr_settype(&attr, type & mtx_recursive ? PTHREAD_MUTEX_RECURSIVE : PTHREAD_MUTEX_NORMAL);
    int error = pthread_mutex_init(mutex, &attr);
    pthread_mutexattr_destroy(&attr);
    return result(error);
}

int mtx_lock(mtx_t *mutex) { return result(pthread_mutex_lock(mutex)); }

int mtx_timedlock(mtx_t *__restrict mutex, const struct timespec *__restrict time_point) {
    return result(pthread_mutex_timedlock(mutex, time_point));
}

int mtx_trylock(mtx_t *mutex) { return result(pthread_mutex_trylock(mutex)); }

int mtx_unlock(mtx_t *mutex) { return result(pthread_mutex_unlock(mutex)); }

void mtx_destroy(mtx_t *mutex) { pthread_mutex_destroy(mutex); }

void call_once(once_flag *flag, void (*func)(void)) { pthread_once(flag, func); }

int cnd_init(cnd_t *cond) { return result(pthread_cond_init(cond, NULL)); }

int cnd_signal(cnd_t *cond) { return result(pthread_cond_signal(cond)); }

int cnd_broadcast(cnd_t *cond) { return result(pthread_cond_broadcast(cond)); }

int cnd_wait(cnd_t *cond, mtx_t *mutex) { return result(pthread_cond_wait(cond, mutex)); }

int cnd_timedwait(cnd_t *__restrict cond, mtx_t *__restrict mutex, const struct timespec *__restrict time_point) {
    return result(pthread_cond_timedwait(cond, mutex, time_point));
}

void cnd_destroy(cnd_t *cond) { pthread_cond_destroy(cond); }

int tss_create(tss_t *key, tss_dtor_t destructor) { return result(pthread_key_create(key, destructor)); }

void *tss_get(tss_t key) { return pthread_getspecific(key); }

int tss_set(tss_t key, void *value) { return result(pthread_setspecific(key, value)); }

void tss_delete(tss_t key) { pthread_key_delete(key); }

#endif
