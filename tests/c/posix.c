/* POSIX's threads, mutexes, condition variables, keys, once, barriers, read-write locks, semaphores, clocks,
 * timers and message queues, held to what POSIX says of each, with what each refuses. */
#include <errno.h>
#include <fcntl.h>
#include <hermes/test.h>
#include <limits.h>
#include <mqueue.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define STACK 4096

static long long now_ms(clockid_t clock) {
    struct timespec t;
    clock_gettime(clock, &t);
    return t.tv_sec * 1000LL + t.tv_nsec / 1000000;
}

static struct timespec in_ms(clockid_t clock, long ms) {
    struct timespec t;
    clock_gettime(clock, &t);
    t.tv_nsec += (ms % 1000) * 1000000;
    t.tv_sec += ms / 1000 + t.tv_nsec / 1000000000;
    t.tv_nsec %= 1000000000;
    return t;
}

static pthread_t start(void *(*entry)(void *), void *arg) {
    pthread_t thread;
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setstacksize(&attr, STACK);
    CHECK_EQ(pthread_create(&thread, &attr, entry, arg), 0);
    pthread_attr_destroy(&attr);
    return thread;
}

static void *add_one(void *arg) { return (void *)((intptr_t)arg + 1); }

static void *exit_early(void *arg) {
    (void)arg;
    pthread_exit((void *)77);
}

static void threads_return_and_exit_with_values(void) {
    void *value;
    pthread_t a = start(add_one, (void *)41), b = start(exit_early, NULL);
    CHECK_EQ(pthread_join(a, &value), 0);
    CHECK_EQ((intptr_t)value, 42);
    CHECK_EQ(pthread_join(b, &value), 0);
    CHECK_EQ((intptr_t)value, 77);
    /* Joined, so gone: a second join finds no such thread, though its slot may have another now. */
    CHECK_EQ(pthread_join(a, &value), ESRCH);
    CHECK_EQ(pthread_join(pthread_self(), &value), EDEADLK);
    CHECK(pthread_equal(pthread_self(), pthread_self()));
    CHECK(!pthread_equal(a, b));
}

static void *nap_then_return(void *arg) {
    usleep(5000);
    return arg;
}

static void stale_handles_name_nobody(void) {
    /* The next thread takes the slot the last one freed: its handle is another, and the old one is nobody's. */
    pthread_t first = start(add_one, NULL);
    CHECK_EQ(pthread_join(first, NULL), 0);
    /* The kernel gives slots out in turn, so going round them all puts a thread in first's slot. */
    for (int i = 0; i <= CONFIG_MAX_THREADS; i++) {
        pthread_t second = start(nap_then_return, (void *)9);
        CHECK(!pthread_equal(first, second));
        CHECK_EQ(pthread_join(first, NULL), ESRCH);
        CHECK_EQ(pthread_detach(first), ESRCH);
        void *value;
        CHECK_EQ(pthread_join(second, &value), 0);
        CHECK_EQ((intptr_t)value, 9);
    }
}

static volatile int detached_ran;
static void *mark(void *arg) {
    (void)arg;
    detached_ran = 1;
    return NULL;
}

static void *wait_a_while(void *arg) {
    (void)arg;
    usleep(20000);
    return NULL;
}

static void detached_threads_cant_be_joined(void) {
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    CHECK_EQ(pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED), 0);
    CHECK_EQ(pthread_attr_setdetachstate(&attr, 7), EINVAL);
    pthread_t thread;
    detached_ran = 0;
    CHECK_EQ(pthread_create(&thread, &attr, mark, NULL), 0);
    pthread_attr_destroy(&attr);
    CHECK_EQ(pthread_join(thread, NULL), EINVAL);
    while (!detached_ran) {
        usleep(1000);
    }
    pthread_t other = start(wait_a_while, NULL);
    CHECK_EQ(pthread_detach(other), 0);
    CHECK_EQ(pthread_detach(other), EINVAL);
    CHECK_EQ(pthread_join(other, NULL), EINVAL);
    /* Many more than there are slots, each detached, each tidied away once done. */
    for (int i = 0; i < 3 * CONFIG_MAX_THREADS; i++) {
        pthread_t t = start(add_one, NULL);
        CHECK_EQ(pthread_detach(t), 0);
        usleep(2000);
    }
}

struct locker {
    pthread_mutex_t *mutex;
    int result;
};

static void *try_to_unlock(void *arg) {
    struct locker *l = arg;
    l->result = pthread_mutex_unlock(l->mutex);
    return NULL;
}

static void *try_to_lock(void *arg) {
    struct locker *l = arg;
    l->result = pthread_mutex_trylock(l->mutex);
    if (l->result == 0) {
        pthread_mutex_unlock(l->mutex);
    }
    return NULL;
}

static int run_locker(void *(*entry)(void *), pthread_mutex_t *mutex) {
    struct locker l = {mutex, -1};
    pthread_join(start(entry, &l), NULL);
    return l.result;
}

static void mutex_init_type(pthread_mutex_t *mutex, int type) {
    pthread_mutexattr_t attr;
    CHECK_EQ(pthread_mutexattr_init(&attr), 0);
    CHECK_EQ(pthread_mutexattr_settype(&attr, type), 0);
    int got;
    CHECK_EQ(pthread_mutexattr_gettype(&attr, &got), 0);
    CHECK_EQ(got, type);
    CHECK_EQ(pthread_mutex_init(mutex, &attr), 0);
    pthread_mutexattr_destroy(&attr);
}

static void normal_mutex_deadlocks_on_itself(void) {
    pthread_mutex_t mutex;
    mutex_init_type(&mutex, PTHREAD_MUTEX_NORMAL);
    CHECK_EQ(pthread_mutex_lock(&mutex), 0);
    CHECK_EQ(pthread_mutex_trylock(&mutex), EBUSY);
    /* A second lock by its owner waits for good, or here until the timeout, rather than counting. */
    long long before = now_ms(CLOCK_REALTIME);
    struct timespec deadline = in_ms(CLOCK_REALTIME, 30);
    CHECK_EQ(pthread_mutex_timedlock(&mutex, &deadline), ETIMEDOUT);
    CHECK(now_ms(CLOCK_REALTIME) - before >= 30);
    CHECK_EQ(run_locker(try_to_lock, &mutex), EBUSY);
    CHECK_EQ(run_locker(try_to_unlock, &mutex), EPERM);
    CHECK_EQ(pthread_mutex_unlock(&mutex), 0);
    CHECK_EQ(run_locker(try_to_lock, &mutex), 0);
    CHECK_EQ(pthread_mutex_destroy(&mutex), 0);
}

static void errorcheck_mutex_says_so(void) {
    pthread_mutex_t mutex;
    mutex_init_type(&mutex, PTHREAD_MUTEX_ERRORCHECK);
    CHECK_EQ(pthread_mutex_unlock(&mutex), EPERM);
    CHECK_EQ(pthread_mutex_lock(&mutex), 0);
    CHECK_EQ(pthread_mutex_lock(&mutex), EDEADLK);
    CHECK_EQ(pthread_mutex_trylock(&mutex), EDEADLK);
    CHECK_EQ(run_locker(try_to_unlock, &mutex), EPERM);
    CHECK_EQ(pthread_mutex_unlock(&mutex), 0);
    CHECK_EQ(pthread_mutex_unlock(&mutex), EPERM);
    CHECK_EQ(pthread_mutex_destroy(&mutex), 0);
}

static void recursive_mutex_counts(void) {
    pthread_mutex_t mutex;
    mutex_init_type(&mutex, PTHREAD_MUTEX_RECURSIVE);
    for (int i = 0; i < 3; i++) {
        CHECK_EQ(pthread_mutex_lock(&mutex), 0);
    }
    CHECK_EQ(pthread_mutex_trylock(&mutex), 0);
    for (int i = 0; i < 3; i++) {
        CHECK_EQ(pthread_mutex_unlock(&mutex), 0);
        CHECK_EQ(run_locker(try_to_lock, &mutex), EBUSY);
    }
    CHECK_EQ(pthread_mutex_unlock(&mutex), 0);
    CHECK_EQ(run_locker(try_to_lock, &mutex), 0);
    CHECK_EQ(pthread_mutex_unlock(&mutex), EPERM);
    CHECK_EQ(pthread_mutex_destroy(&mutex), 0);
}

static pthread_mutex_t statically = PTHREAD_MUTEX_INITIALIZER;
static long counter;

static void *count_up(void *arg) {
    for (int i = 0; i < 2000; i++) {
        pthread_mutex_lock(&statically);
        long seen = counter;
        if (i % 97 == 0) {
            sched_yield();
        }
        counter = seen + 1;
        pthread_mutex_unlock(&statically);
    }
    return arg;
}

static void mutexes_keep_out_and_go_away(void) {
    counter = 0;
    pthread_t threads[4];
    for (int i = 0; i < 4; i++) {
        threads[i] = start(count_up, NULL);
    }
    for (int i = 0; i < 4; i++) {
        pthread_join(threads[i], NULL);
    }
    CHECK_EQ(counter, 8000);
    pthread_mutex_lock(&statically);
    CHECK_EQ(pthread_mutex_destroy(&statically), EBUSY);
    pthread_mutex_unlock(&statically);
    CHECK_EQ(pthread_mutex_destroy(&statically), 0);
    CHECK_EQ(pthread_mutex_lock(&statically), EINVAL);
    CHECK_EQ(pthread_mutex_init(&statically, NULL), 0);
    CHECK_EQ(pthread_mutex_lock(&statically), 0);
    CHECK_EQ(pthread_mutex_unlock(&statically), 0);
    pthread_mutexattr_t attr;
    pthread_mutexattr_init(&attr);
    CHECK_EQ(pthread_mutexattr_setprotocol(&attr, PTHREAD_PRIO_PROTECT), ENOTSUP);
    CHECK_EQ(pthread_mutexattr_setprotocol(&attr, PTHREAD_PRIO_INHERIT), 0);
    CHECK_EQ(pthread_mutexattr_settype(&attr, 99), EINVAL);
}

static pthread_mutex_t cv_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
static int ready, woken;

static void *wait_for_ready(void *arg) {
    pthread_mutex_lock(&cv_mutex);
    while (!ready) {
        pthread_cond_wait(&cv, &cv_mutex);
    }
    woken++;
    pthread_mutex_unlock(&cv_mutex);
    return arg;
}

static void condition_variables_wake_waiters(void) {
    ready = woken = 0;
    pthread_t threads[3];
    for (int i = 0; i < 3; i++) {
        threads[i] = start(wait_for_ready, NULL);
    }
    usleep(20000);
    pthread_mutex_lock(&cv_mutex);
    CHECK_EQ(woken, 0);
    ready = 1;
    pthread_cond_broadcast(&cv);
    pthread_mutex_unlock(&cv_mutex);
    for (int i = 0; i < 3; i++) {
        pthread_join(threads[i], NULL);
    }
    CHECK_EQ(woken, 3);
    /* Waiting without the mutex is refused. */
    CHECK_EQ(pthread_cond_wait(&cv, &cv_mutex), EPERM);
    CHECK_EQ(pthread_cond_signal(&cv), 0);
}

static void timed_waits_end_after_their_deadline(void) {
    pthread_condattr_t attr;
    pthread_condattr_init(&attr);
    CHECK_EQ(pthread_condattr_setclock(&attr, CLOCK_MONOTONIC), 0);
    CHECK_EQ(pthread_condattr_setclock(&attr, CLOCK_PROCESS_CPUTIME_ID), EINVAL);
    pthread_cond_t monotonic;
    CHECK_EQ(pthread_cond_init(&monotonic, &attr), 0);
    pthread_mutex_lock(&cv_mutex);
    long long before = now_ms(CLOCK_MONOTONIC);
    struct timespec deadline = in_ms(CLOCK_MONOTONIC, 50);
    CHECK_EQ(pthread_cond_timedwait(&monotonic, &cv_mutex, &deadline), ETIMEDOUT);
    CHECK(now_ms(CLOCK_MONOTONIC) - before >= 50);
    before = now_ms(CLOCK_REALTIME);
    deadline = in_ms(CLOCK_REALTIME, 30);
    CHECK_EQ(pthread_cond_timedwait(&cv, &cv_mutex, &deadline), ETIMEDOUT);
    CHECK(now_ms(CLOCK_REALTIME) - before >= 30);
    struct timespec bad = {0, 1000000000};
    CHECK_EQ(pthread_cond_timedwait(&cv, &cv_mutex, &bad), EINVAL);
    pthread_mutex_unlock(&cv_mutex);
    CHECK_EQ(pthread_cond_destroy(&monotonic), 0);
}

static void *errno_of_its_own(void *arg) {
    errno = (int)(intptr_t)arg;
    usleep(20000);
    return (void *)(intptr_t)errno;
}

static void *errno_at_start(void *arg) {
    (void)arg;
    return (void *)(intptr_t)errno;
}

static void errno_is_per_thread(void) {
    errno = 0;
    pthread_t a = start(errno_of_its_own, (void *)(intptr_t)EIO);
    pthread_t b = start(errno_of_its_own, (void *)(intptr_t)ENOENT);
    errno = EAGAIN;
    void *got_a, *got_b;
    pthread_join(a, &got_a);
    pthread_join(b, &got_b);
    CHECK_EQ((intptr_t)got_a, EIO);
    CHECK_EQ((intptr_t)got_b, ENOENT);
    CHECK_EQ(errno, EAGAIN);
    /* A new thread starts with none, whatever its slot's last thread left: round all the slots, as the
     * kernel gives them out in turn. */
    for (int i = 0; i <= CONFIG_MAX_THREADS; i++) {
        pthread_t c = start(errno_at_start, NULL);
        void *got_c;
        pthread_join(c, &got_c);
        CHECK_EQ((intptr_t)got_c, 0);
    }
}

static pthread_key_t key;
static int destroyed;
static void destructor(void *value) { destroyed += (int)(intptr_t)value; }

static void *use_key(void *arg) {
    CHECK(pthread_getspecific(key) == NULL);
    CHECK_EQ(pthread_setspecific(key, arg), 0);
    usleep(10000);
    return pthread_getspecific(key);
}

static int once_runs;
static pthread_once_t once = PTHREAD_ONCE_INIT;
static void run_once(void) {
    once_runs++;
    usleep(10000);
}
static void *call_once(void *arg) {
    pthread_once(&once, run_once);
    return arg;
}

static void keys_and_once(void) {
    destroyed = 0;
    CHECK_EQ(pthread_key_create(&key, destructor), 0);
    pthread_t a = start(use_key, (void *)5), b = start(use_key, (void *)7);
    void *got_a, *got_b;
    pthread_join(a, &got_a);
    pthread_join(b, &got_b);
    CHECK_EQ((intptr_t)got_a, 5);
    CHECK_EQ((intptr_t)got_b, 7);
    CHECK_EQ(destroyed, 12);
    CHECK(pthread_getspecific(key) == NULL);
    CHECK_EQ(pthread_key_delete(key), 0);
    CHECK_EQ(pthread_setspecific(key, (void *)1), EINVAL);
    pthread_t threads[3];
    for (int i = 0; i < 3; i++) {
        threads[i] = start(call_once, NULL);
    }
    for (int i = 0; i < 3; i++) {
        pthread_join(threads[i], NULL);
    }
    CHECK_EQ(once_runs, 1);
}

static pthread_barrier_t barrier;
static void *at_barrier(void *arg) {
    (void)arg;
    return (void *)(intptr_t)pthread_barrier_wait(&barrier);
}

static pthread_rwlock_t rwlock = PTHREAD_RWLOCK_INITIALIZER;
static void *try_read(void *arg) {
    (void)arg;
    int result = pthread_rwlock_tryrdlock(&rwlock);
    if (result == 0) {
        pthread_rwlock_unlock(&rwlock);
    }
    return (void *)(intptr_t)result;
}

static void *write_then_unlock(void *arg) {
    (void)arg;
    int result = pthread_rwlock_wrlock(&rwlock);
    if (result == 0) {
        pthread_rwlock_unlock(&rwlock);
    }
    return (void *)(intptr_t)result;
}

static void barriers_and_rwlocks(void) {
    CHECK_EQ(pthread_barrier_init(&barrier, NULL, 0), EINVAL);
    CHECK_EQ(pthread_barrier_init(&barrier, NULL, 3), 0);
    pthread_t a = start(at_barrier, NULL), b = start(at_barrier, NULL);
    int serial = pthread_barrier_wait(&barrier) == PTHREAD_BARRIER_SERIAL_THREAD;
    void *ra, *rb;
    pthread_join(a, &ra);
    pthread_join(b, &rb);
    serial += ((intptr_t)ra == PTHREAD_BARRIER_SERIAL_THREAD) + ((intptr_t)rb == PTHREAD_BARRIER_SERIAL_THREAD);
    CHECK_EQ(serial, 1);
    CHECK_EQ(pthread_barrier_destroy(&barrier), 0);

    CHECK_EQ(pthread_rwlock_rdlock(&rwlock), 0);
    CHECK_EQ(pthread_rwlock_rdlock(&rwlock), 0);
    void *result;
    pthread_join(start(try_read, NULL), &result);
    CHECK_EQ((intptr_t)result, 0);
    CHECK_EQ(pthread_rwlock_trywrlock(&rwlock), EBUSY);
    CHECK_EQ(pthread_rwlock_unlock(&rwlock), 0);
    CHECK_EQ(pthread_rwlock_unlock(&rwlock), 0);
    CHECK_EQ(pthread_rwlock_wrlock(&rwlock), 0);
    pthread_join(start(try_read, NULL), &result);
    CHECK_EQ((intptr_t)result, EBUSY);
    CHECK_EQ(pthread_rwlock_wrlock(&rwlock), EDEADLK);
    CHECK_EQ(pthread_rwlock_unlock(&rwlock), 0);
    CHECK_EQ(pthread_rwlock_unlock(&rwlock), EPERM);
    /* A writer of the same priority waiting keeps new readers out, so that readers can't starve it. */
    CHECK_EQ(pthread_rwlock_rdlock(&rwlock), 0);
    pthread_t writer = start(write_then_unlock, NULL);
    usleep(10000);
    pthread_join(start(try_read, NULL), &result);
    CHECK_EQ((intptr_t)result, EBUSY);
    CHECK_EQ(pthread_rwlock_unlock(&rwlock), 0);
    pthread_join(writer, &result);
    CHECK_EQ((intptr_t)result, 0);
}

static sem_t sem;
static void *post_later(void *arg) {
    (void)arg;
    usleep(20000);
    sem_post(&sem);
    return NULL;
}

static void semaphores_count_and_time_out(void) {
    CHECK_EQ(sem_init(&sem, 0, 2), 0);
    int value;
    CHECK_EQ(sem_getvalue(&sem, &value), 0);
    CHECK_EQ(value, 2);
    CHECK_EQ(sem_wait(&sem), 0);
    CHECK_EQ(sem_trywait(&sem), 0);
    errno = 0;
    CHECK_EQ(sem_trywait(&sem), -1);
    CHECK_EQ(errno, EAGAIN);
    long long before = now_ms(CLOCK_REALTIME);
    struct timespec deadline = in_ms(CLOCK_REALTIME, 40);
    CHECK_EQ(sem_timedwait(&sem, &deadline), -1);
    CHECK_EQ(errno, ETIMEDOUT);
    CHECK(now_ms(CLOCK_REALTIME) - before >= 40);
    pthread_t poster = start(post_later, NULL);
    CHECK_EQ(sem_wait(&sem), 0);
    pthread_join(poster, NULL);
    /* A deadline that's wrong isn't looked at when it needn't be. */
    sem_post(&sem);
    struct timespec bad = {0, -1};
    CHECK_EQ(sem_timedwait(&sem, &bad), 0);
    CHECK_EQ(sem_timedwait(&sem, &bad), -1);
    CHECK_EQ(errno, EINVAL);
    CHECK_EQ(sem_destroy(&sem), 0);
    CHECK_EQ(sem_post(&sem), -1);
    CHECK_EQ(errno, EINVAL);
    CHECK_EQ(sem_init(&sem, 0, (unsigned)SEM_VALUE_MAX + 1), -1);

    sem_t *named = sem_open("/hermes", O_CREAT | O_EXCL, 0600, 1);
    CHECK(named != SEM_FAILED);
    CHECK(sem_open("/hermes", O_CREAT | O_EXCL, 0600, 1) == SEM_FAILED);
    CHECK_EQ(errno, EEXIST);
    sem_t *again = sem_open("/hermes", 0);
    CHECK(again == named);
    CHECK_EQ(sem_wait(again), 0);
    CHECK_EQ(sem_trywait(named), -1);
    CHECK_EQ(sem_unlink("/hermes"), 0);
    CHECK(sem_open("/hermes", 0) == SEM_FAILED);
    CHECK_EQ(errno, ENOENT);
    CHECK_EQ(sem_close(again), 0);
    CHECK_EQ(sem_close(named), 0);
    CHECK(sem_open("bad", O_CREAT, 0600, 0) == SEM_FAILED);
    CHECK_EQ(errno, EINVAL);
}

static void clocks_and_sleeping(void) {
    struct timespec res;
    CHECK_EQ(clock_getres(CLOCK_MONOTONIC, &res), 0);
    CHECK(res.tv_sec == 0 && res.tv_nsec > 0);
    long long before = now_ms(CLOCK_MONOTONIC);
    struct timespec nap = {0, 25000000};
    CHECK_EQ(nanosleep(&nap, NULL), 0);
    CHECK(now_ms(CLOCK_MONOTONIC) - before >= 25);
    struct timespec bad = {0, 1000000000};
    CHECK_EQ(nanosleep(&bad, NULL), -1);
    CHECK_EQ(errno, EINVAL);
    before = now_ms(CLOCK_MONOTONIC);
    struct timespec until = in_ms(CLOCK_MONOTONIC, 20);
    CHECK_EQ(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &until, NULL), 0);
    CHECK(now_ms(CLOCK_MONOTONIC) - before >= 20);
    /* Setting the time of day moves CLOCK_REALTIME and not CLOCK_MONOTONIC. */
    long long monotonic = now_ms(CLOCK_MONOTONIC);
    struct timespec y2k = {946684800, 0};
    CHECK_EQ(clock_settime(CLOCK_REALTIME, &y2k), 0);
    CHECK(time(NULL) >= 946684800 && time(NULL) < 946684800 + 5);
    CHECK(now_ms(CLOCK_MONOTONIC) - monotonic < 1000);
    CHECK_EQ(clock_settime(CLOCK_MONOTONIC, &y2k), -1);
    CHECK_EQ(errno, EINVAL);
    CHECK_EQ(clock_gettime(42, &res), -1);
    CHECK_EQ(errno, EINVAL);
}

static volatile int fired;
static pthread_t fired_on;
static void on_timer(union sigval value) {
    fired += value.sival_int;
    fired_on = pthread_self();
}

static timer_t slow_timer_id;
static volatile int slow_overrun;
static void slow_timer(union sigval value) {
    (void)value;
    usleep(30000);
    int overrun = timer_getoverrun(slow_timer_id);
    if (overrun > slow_overrun) {
        slow_overrun = overrun;
    }
}

static void timers_notify_on_a_thread(void) {
    struct sigevent event = {.sigev_notify = SIGEV_THREAD, .sigev_notify_function = on_timer, .sigev_value.sival_int = 1};
    timer_t timer;
    CHECK_EQ(timer_create(CLOCK_MONOTONIC, &event, &timer), 0);
    struct itimerspec spec = {.it_value = {0, 10000000}, .it_interval = {0, 10000000}};
    fired = 0;
    CHECK_EQ(timer_settime(timer, 0, &spec, NULL), 0);
    struct itimerspec left;
    CHECK_EQ(timer_gettime(timer, &left), 0);
    CHECK(left.it_value.tv_nsec > 0 && left.it_value.tv_nsec <= 10000000);
    CHECK_EQ(left.it_interval.tv_nsec, 10000000);
    usleep(105000);
    struct itimerspec stop = {0};
    CHECK_EQ(timer_settime(timer, 0, &stop, &left), 0);
    int count = fired;
    CHECK(count >= 8 && count <= 11);
    CHECK(!pthread_equal(fired_on, pthread_self()));
    usleep(30000);
    CHECK_EQ(fired, count);
    CHECK_EQ(timer_getoverrun(timer), 0);
    CHECK_EQ(timer_delete(timer), 0);
    CHECK_EQ(timer_delete(timer), -1);
    CHECK_EQ(errno, EINVAL);

    /* SIGEV_NONE: nothing's told, and the time left is there to be asked. */
    struct sigevent none = {.sigev_notify = SIGEV_NONE};
    CHECK_EQ(timer_create(CLOCK_REALTIME, &none, &timer), 0);
    struct itimerspec once = {.it_value = {1, 0}};
    CHECK_EQ(timer_settime(timer, 0, &once, NULL), 0);
    CHECK_EQ(timer_gettime(timer, &left), 0);
    CHECK(left.it_value.tv_sec == 0 && left.it_value.tv_nsec > 900000000);
    CHECK_EQ(timer_delete(timer), 0);
    /* A notification that takes longer than the period: the expiries in between are overruns. */
    struct sigevent slow = {.sigev_notify = SIGEV_THREAD, .sigev_notify_function = slow_timer};
    CHECK_EQ(timer_create(CLOCK_MONOTONIC, &slow, &timer), 0);
    slow_timer_id = timer;
    struct itimerspec often = {.it_value = {0, 5000000}, .it_interval = {0, 5000000}};
    slow_overrun = -1;
    CHECK_EQ(timer_settime(timer, 0, &often, NULL), 0);
    usleep(120000);
    CHECK_EQ(timer_settime(timer, 0, &stop, NULL), 0);
    CHECK(slow_overrun >= 3);
    CHECK_EQ(timer_delete(timer), 0);

    struct sigevent signal = {.sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGALRM};
    CHECK_EQ(timer_create(CLOCK_REALTIME, &signal, &timer), -1);
    CHECK_EQ(errno, ENOTSUP);
}

static void message_queues_by_priority(void) {
    struct mq_attr attr = {.mq_maxmsg = 4, .mq_msgsize = 16};
    mqd_t q = mq_open("/queue", O_CREAT | O_RDWR | O_NONBLOCK, 0600, &attr);
    CHECK(q >= 0);
    CHECK_EQ(mq_send(q, "low", 4, 1), 0);
    CHECK_EQ(mq_send(q, "high", 5, 9), 0);
    CHECK_EQ(mq_send(q, "low2", 5, 1), 0);
    CHECK_EQ(mq_send(q, "mid", 4, 5), 0);
    CHECK_EQ(mq_send(q, "full", 5, 1), -1);
    CHECK_EQ(errno, EAGAIN);
    CHECK_EQ(mq_send(q, "this message is too long", 25, 1), -1);
    CHECK_EQ(errno, EMSGSIZE);
    struct mq_attr got;
    CHECK_EQ(mq_getattr(q, &got), 0);
    CHECK(got.mq_curmsgs == 4 && got.mq_maxmsg == 4 && got.mq_msgsize == 16 && (got.mq_flags & O_NONBLOCK));
    char buffer[16];
    unsigned priority;
    const char *order[] = {"high", "mid", "low", "low2"};
    const unsigned priorities[] = {9, 5, 1, 1};
    for (int i = 0; i < 4; i++) {
        CHECK_EQ(mq_receive(q, buffer, sizeof(buffer), &priority), (ssize_t)strlen(order[i]) + 1);
        CHECK_STR(buffer, order[i]);
        CHECK_EQ(priority, priorities[i]);
    }
    CHECK_EQ(mq_receive(q, buffer, sizeof(buffer), NULL), -1);
    CHECK_EQ(errno, EAGAIN);
    CHECK_EQ(mq_receive(q, buffer, 8, NULL), -1);
    CHECK_EQ(errno, EMSGSIZE);
    /* Blocking now, and only until a deadline. */
    struct mq_attr blocking = {.mq_flags = 0};
    CHECK_EQ(mq_setattr(q, &blocking, NULL), 0);
    long long before = now_ms(CLOCK_REALTIME);
    struct timespec deadline = in_ms(CLOCK_REALTIME, 30);
    CHECK_EQ(mq_timedreceive(q, buffer, sizeof(buffer), NULL, &deadline), -1);
    CHECK_EQ(errno, ETIMEDOUT);
    CHECK(now_ms(CLOCK_REALTIME) - before >= 30);
    mqd_t reader = mq_open("/queue", O_RDONLY);
    CHECK(reader >= 0);
    CHECK_EQ(mq_send(reader, "x", 2, 0), -1);
    CHECK_EQ(errno, EBADF);
    CHECK_EQ(mq_send(q, "x", 2, 0), 0);
    CHECK_EQ(mq_receive(reader, buffer, sizeof(buffer), NULL), 2);
    CHECK(mq_open("/queue", O_CREAT | O_EXCL | O_RDWR, 0600, &attr) == -1);
    CHECK_EQ(errno, EEXIST);
    CHECK_EQ(mq_unlink("/queue"), 0);
    CHECK(mq_open("/queue", O_RDWR) == -1);
    CHECK_EQ(errno, ENOENT);
    /* Still usable by those that have it open. */
    CHECK_EQ(mq_send(q, "y", 2, 0), 0);
    CHECK_EQ(mq_close(reader), 0);
    CHECK_EQ(mq_close(q), 0);
    CHECK_EQ(mq_close(q), -1);
    CHECK_EQ(errno, EBADF);
}

static volatile int order_log[2], order_at;
static void *note(void *arg) {
    order_log[order_at++] = (int)(intptr_t)arg;
    return NULL;
}

static void priorities_are_posix_ones(void) {
    int max = sched_get_priority_max(SCHED_FIFO), min = sched_get_priority_min(SCHED_FIFO);
    CHECK(max > min);
    CHECK_EQ(sched_get_priority_max(1234), -1);
    struct sched_param param = {.sched_priority = min + 3};
    CHECK_EQ(pthread_setschedparam(pthread_self(), SCHED_FIFO, &param), 0);
    int policy;
    struct sched_param got;
    CHECK_EQ(pthread_getschedparam(pthread_self(), &policy, &got), 0);
    CHECK_EQ(got.sched_priority, min + 3);
    /* One above the caller runs at once; one below waits for it to block. */
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setinheritsched(&attr, PTHREAD_EXPLICIT_SCHED);
    pthread_attr_setschedpolicy(&attr, SCHED_FIFO);
    pthread_t low, high;
    order_at = 0;
    param.sched_priority = min + 1;
    pthread_attr_setschedparam(&attr, &param);
    CHECK_EQ(pthread_create(&low, &attr, note, (void *)1), 0);
    param.sched_priority = min + 5;
    pthread_attr_setschedparam(&attr, &param);
    CHECK_EQ(pthread_create(&high, &attr, note, (void *)2), 0);
    CHECK_EQ(order_at, 1);
    CHECK_EQ(order_log[0], 2);
    pthread_join(low, NULL);
    pthread_join(high, NULL);
    CHECK_EQ(order_log[1], 1);
    param.sched_priority = max + 1;
    CHECK_EQ(pthread_attr_setschedparam(&attr, &param), EINVAL);
    CHECK_EQ(pthread_setschedprio(pthread_self(), max + 1), EINVAL);
    CHECK(sysconf(_SC_THREADS) > 0);
    CHECK(sysconf(_SC_MONOTONIC_CLOCK) > 0);
}

static const struct hermes_test_case cases[] = {
    HERMES_CASE(threads_return_and_exit_with_values),
    HERMES_CASE(stale_handles_name_nobody),
    HERMES_CASE(detached_threads_cant_be_joined),
    HERMES_CASE(normal_mutex_deadlocks_on_itself),
    HERMES_CASE(errorcheck_mutex_says_so),
    HERMES_CASE(recursive_mutex_counts),
    HERMES_CASE(mutexes_keep_out_and_go_away),
    HERMES_CASE(condition_variables_wake_waiters),
    HERMES_CASE(timed_waits_end_after_their_deadline),
    HERMES_CASE(errno_is_per_thread),
    HERMES_CASE(keys_and_once),
    HERMES_CASE(barriers_and_rwlocks),
    HERMES_CASE(semaphores_count_and_time_out),
    HERMES_CASE(clocks_and_sleeping),
    HERMES_CASE(timers_notify_on_a_thread),
    HERMES_CASE(message_queues_by_priority),
    HERMES_CASE(priorities_are_posix_ones),
};

int main(void) { return hermes_test_run("c_posix", cases, HERMES_CASES(cases)); }
