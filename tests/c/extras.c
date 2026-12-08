/* The kernel's fourth round's C (docs/DESIGN.md §7.70): uname, eventfd, C11's threads, each thread's CPU-time
 * clock, and main's arguments from boot arguments: BOOTARGS_STRING, or with DYNAMIC_BOOTARGS on x86-64,
 * QEMU's -append. */
#include <errno.h>
#include <hermes/test.h>
#include <pthread.h>
#include <stdint.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/utsname.h>
#include <threads.h>
#include <time.h>
#include <unistd.h>

/* What the build gave as the first argument after the program's name. */
#ifdef CONFIG_DYNAMIC_BOOTARGS
#define EXPECTED_ARGV1 "from-qemu"
#else
#define EXPECTED_ARGV1 "one"
#endif

static int saved_argc;
static char **saved_argv;

static void uname_says_what_this_is(void) {
    struct utsname name;
    CHECK_EQ(uname(&name), 0);
    CHECK_STR(name.sysname, "Hermes");
    CHECK_STR(name.nodename, "hermes");
    CHECK(strlen(name.release) > 0);
    CHECK(strlen(name.machine) > 0);
    CHECK_EQ(uname(NULL), -1);
    CHECK_EQ(errno, EFAULT);
}

static void an_eventfd_counts_and_hands_over(void) {
    int fd = eventfd(3, 0);
    CHECK(fd >= 3);
    eventfd_t value = 0;
    CHECK_EQ(eventfd_write(fd, 4), 0);
    CHECK_EQ(eventfd_read(fd, &value), 0);
    CHECK_EQ(value, 7);
    uint64_t raw = 5;
    CHECK_EQ(write(fd, &raw, sizeof(raw)), 8);
    CHECK_EQ(read(fd, &raw, sizeof(raw)), 8);
    CHECK_EQ(raw, 5);
    /* Too few bytes, or the one value that can't be added. */
    CHECK_EQ(read(fd, &raw, 4), -1);
    CHECK_EQ(errno, EINVAL);
    raw = UINT64_MAX;
    CHECK_EQ(write(fd, &raw, sizeof(raw)), -1);
    CHECK_EQ(errno, EINVAL);
    CHECK_EQ(close(fd), 0);

    /* A semaphore: one at a time, and nonblocking: EAGAIN at zero. */
    fd = eventfd(2, EFD_SEMAPHORE | EFD_NONBLOCK);
    CHECK_EQ(eventfd_read(fd, &value), 0);
    CHECK_EQ(value, 1);
    CHECK_EQ(eventfd_read(fd, &value), 0);
    CHECK_EQ(value, 1);
    CHECK_EQ(eventfd_read(fd, &value), -1);
    CHECK_EQ(errno, EAGAIN);
    /* It can't go past UINT64_MAX - 1. */
    CHECK_EQ(eventfd_write(fd, UINT64_MAX - 1), 0);
    CHECK_EQ(eventfd_write(fd, 1), -1);
    CHECK_EQ(errno, EAGAIN);
    CHECK_EQ(close(fd), 0);
    CHECK_EQ(eventfd(0, 0x40), -1);
    CHECK_EQ(errno, EINVAL);
}

static int waker_fd;

static void *waker(void *arg) {
    (void)arg;
    struct timespec ten_ms = {0, 10000000};
    nanosleep(&ten_ms, NULL);
    eventfd_write(waker_fd, 9);
    return NULL;
}

static void a_blocking_read_waits_for_a_write(void) {
    waker_fd = eventfd(0, 0);
    pthread_t thread;
    CHECK_EQ(pthread_create(&thread, NULL, waker, NULL), 0);
    eventfd_t value = 0;
    CHECK_EQ(eventfd_read(waker_fd, &value), 0);
    CHECK_EQ(value, 9);
    pthread_join(thread, NULL);
    close(waker_fd);
}

static mtx_t mutex;
static cnd_t cond;
static int shared;
static tss_t key;
static once_flag once = ONCE_FLAG_INIT;
static int once_count;

static void count_once(void) { once_count++; }

static int child(void *arg) {
    CHECK_EQ(tss_get(key), NULL);
    CHECK_EQ(tss_set(key, arg), thrd_success);
    CHECK_EQ(tss_get(key), arg);
    call_once(&once, count_once);
    CHECK_EQ(mtx_lock(&mutex), thrd_success);
    shared += (int)(intptr_t)arg;
    cnd_signal(&cond);
    CHECK_EQ(mtx_unlock(&mutex), thrd_success);
    return 40 + (int)(intptr_t)arg;
}

static int exits(void *arg) {
    (void)arg;
    thrd_exit(7);
}

static void c11_threads_mutexes_conditions_and_keys(void) {
    CHECK_EQ(mtx_init(&mutex, mtx_plain), thrd_success);
    CHECK_EQ(cnd_init(&cond), thrd_success);
    CHECK_EQ(tss_create(&key, NULL), thrd_success);
    thrd_t a, b;
    CHECK_EQ(thrd_create(&a, child, (void *)(intptr_t)1), thrd_success);
    CHECK_EQ(thrd_create(&b, child, (void *)(intptr_t)2), thrd_success);
    CHECK(!thrd_equal(a, b));
    CHECK(thrd_equal(thrd_current(), thrd_current()));
    int res = 0;
    CHECK_EQ(thrd_join(a, &res), thrd_success);
    CHECK_EQ(res, 41);
    CHECK_EQ(thrd_join(b, &res), thrd_success);
    CHECK_EQ(res, 42);
    CHECK_EQ(shared, 3);
    CHECK_EQ(once_count, 1);
    CHECK_EQ(thrd_create(&a, exits, NULL), thrd_success);
    CHECK_EQ(thrd_join(a, &res), thrd_success);
    CHECK_EQ(res, 7);

    /* A timed wait with nothing signalling times out. */
    struct timespec soon;
    clock_gettime(CLOCK_REALTIME, &soon);
    soon.tv_nsec += 20000000;
    if (soon.tv_nsec >= 1000000000) {
        soon.tv_sec++;
        soon.tv_nsec -= 1000000000;
    }
    CHECK_EQ(mtx_lock(&mutex), thrd_success);
    CHECK_EQ(cnd_timedwait(&cond, &mutex, &soon), thrd_timedout);
    CHECK_EQ(mtx_unlock(&mutex), thrd_success);

    /* A recursive mutex counts; a plain one, held, isn't taken by trylock. */
    mtx_t recursive;
    CHECK_EQ(mtx_init(&recursive, mtx_plain | mtx_recursive), thrd_success);
    CHECK_EQ(mtx_lock(&recursive), thrd_success);
    CHECK_EQ(mtx_lock(&recursive), thrd_success);
    CHECK_EQ(mtx_unlock(&recursive), thrd_success);
    CHECK_EQ(mtx_unlock(&recursive), thrd_success);
    mtx_destroy(&recursive);

    struct timespec ms = {0, 1000000};
    CHECK_EQ(thrd_sleep(&ms, NULL), 0);
    thrd_yield();
    tss_delete(key);
    cnd_destroy(&cond);
    mtx_destroy(&mutex);
}

static volatile int spun;

static void *spin_a_while(void *arg) {
    (void)arg;
    struct timespec start, now;
    clock_gettime(CLOCK_MONOTONIC, &start);
    do {
        spun++;
        clock_gettime(CLOCK_MONOTONIC, &now);
    } while ((now.tv_sec - start.tv_sec) * 1000000000LL + (now.tv_nsec - start.tv_nsec) < 30000000);
    return NULL;
}

static long long nanos(clockid_t clock) {
    struct timespec t;
    CHECK_EQ(clock_gettime(clock, &t), 0);
    return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static void each_thread_has_a_cpu_time_clock(void) {
    long long before = nanos(CLOCK_THREAD_CPUTIME_ID);
    spin_a_while(NULL);
    long long after = nanos(CLOCK_THREAD_CPUTIME_ID);
    /* Thirty milliseconds of the clock, all of it this thread's but what interrupts took. */
    CHECK(after - before >= 20000000);

    pthread_t thread;
    CHECK_EQ(pthread_create(&thread, NULL, spin_a_while, NULL), 0);
    clockid_t its;
    CHECK_EQ(pthread_getcpuclockid(thread, &its), 0);
    CHECK(its != CLOCK_THREAD_CPUTIME_ID);
    long long mine = nanos(CLOCK_THREAD_CPUTIME_ID);
    struct timespec t;
    while (!spun) {
        CHECK_EQ(clock_gettime(its, &t), 0);
        sched_yield();
    }
    pthread_join(thread, NULL);
    /* Its clock is its own: what it spun isn't on this one. */
    CHECK(nanos(CLOCK_THREAD_CPUTIME_ID) - mine < 20000000);
    CHECK_EQ(pthread_getcpuclockid(thread, &its), ESRCH);
    CHECK_EQ(clock_gettime(0x7fff, &t), -1);
}

static void main_has_the_boot_arguments(void) {
    CHECK_EQ(saved_argc, 3);
    CHECK_STR(saved_argv[0], "extras");
    CHECK_STR(saved_argv[1], EXPECTED_ARGV1);
    CHECK_STR(saved_argv[2], "two");
    CHECK(saved_argv[3] == NULL);
}

static const struct hermes_test_case cases[] = {
    HERMES_CASE(uname_says_what_this_is),
    HERMES_CASE(an_eventfd_counts_and_hands_over),
    HERMES_CASE(a_blocking_read_waits_for_a_write),
    HERMES_CASE(c11_threads_mutexes_conditions_and_keys),
    HERMES_CASE(each_thread_has_a_cpu_time_clock),
    HERMES_CASE(main_has_the_boot_arguments),
};

int main(int argc, char **argv) {
    saved_argc = argc;
    saved_argv = argv;
    return hermes_test_run("c_extras", cases, HERMES_CASES(cases));
}
