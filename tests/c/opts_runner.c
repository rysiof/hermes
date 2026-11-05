/* Runs Open POSIX Test Suite programs one after another in one image, each as a case: its main on a thread
 * of its own, which ends at main's return or at exit, from whichever of its threads. PTS_PASS is a pass;
 * anything else, or no end within the time a case has, fails the run, as the suite's own runner would
 * count it. The table of programs is opts.bzl's. */
#include <hermes.h>
#include <limits.h>
#include <mqueue.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

struct opts_case {
    const char *name;
    int (*main)(int argc, char **argv);
};

extern const struct opts_case opts_cases[];
extern const unsigned opts_count;
extern void (*__hermes_exit_hook)(int status);

#define CASE_STACK 16384
#define CASE_SECONDS 30
#define LEFTOVER_MS 5000

size_t __hermes_c_threads_running(void);

static hermes_sem_t done;
static volatile int status;
static volatile int ended;
static const struct opts_case *current;
static pthread_key_t main_key;

/* A case's end, once: by main returning, by exit, or by main's pthread_exit, which a process takes as
 * exiting with 0 once its other threads have, and which here is taken as that at once. */
static hermes_mutex_t ending = HERMES_MUTEX_INIT;

static void end_case(int code) {
    hermes_mutex_lock(&ending, HERMES_FOREVER);
    if (!ended) {
        ended = 1;
        status = code;
        hermes_sem_give(&done);
    }
    hermes_mutex_unlock(&ending);
}

static void exit_case(int code) {
    end_case(code);
    pthread_exit(NULL);
}

static void main_ended(void *value) {
    (void)value;
    end_case(0);
}

/* What a process's end would take away, which the next program would otherwise find used up: its keys, its
 * timers and its message queue descriptors. These go by the numbers lib/c gives them, which are its own. */
static void tear_down(void) {
    for (pthread_key_t key = 1; key <= PTHREAD_KEYS_MAX; key++) {
        if (key != main_key) {
            pthread_key_delete(key);
        }
    }
    for (timer_t timer = 0; timer < TIMER_MAX; timer++) {
        timer_delete(timer);
    }
    for (mqd_t queue = 0; queue < MQ_OPEN_MAX; queue++) {
        mq_close(queue);
    }
}

static void run(void *arg) {
    (void)arg;
    char *argv[] = {(char *)current->name, NULL};
    pthread_setspecific(main_key, (void *)1);
    end_case(current->main(1, argv));
}

int main(void) {
    hermes_sem_init(&done, 0, 1);
    pthread_key_create(&main_key, main_ended);
    __hermes_exit_hook = exit_case;
    printf("HERMES-TEST-BEGIN suite=opts cases=%u\n", opts_count);
    unsigned passed = 0;
    for (unsigned i = 0; i < opts_count; i++) {
        current = &opts_cases[i];
        status = -1;
        ended = 0;
        printf("--- %s\n", current->name);
        hermes_thread_t thread;
        if (hermes_thread_create(&thread, run, NULL, CASE_STACK, CONFIG_MAIN_THREAD_PRIORITY) != 0) {
            printf("HERMES-CASE name=%s result=FAIL no thread for it\n", current->name);
            continue;
        }
        if (hermes_sem_take(&done, CASE_SECONDS * 1000) != 0) {
            printf("HERMES-CASE name=%s result=FAIL timed out\n", current->name);
            continue;
        }
        /* Its main thread may still be on its way out, or blocked for good if exit came from another, and
         * other threads of its may still be going. Those that end in time do before the next program runs,
         * so that what they say is theirs. */
        hermes_thread_detach(thread);
        for (int waited = 0; __hermes_c_threads_running() > 0 && waited < LEFTOVER_MS; waited += 10) {
            hermes_sleep_ms(10);
        }
        if (__hermes_c_threads_running() > 0) {
            printf("(%u of its threads are still there)\n", (unsigned)__hermes_c_threads_running());
        }
        tear_down();
        if (status == 0) {
            printf("HERMES-CASE name=%s result=PASS\n", current->name);
            passed++;
        } else {
            printf("HERMES-CASE name=%s result=FAIL status %d\n", current->name, status);
        }
    }
    __hermes_exit_hook = NULL;
    printf("HERMES-TEST-END passed=%u failed=%u skipped=0\n", passed, opts_count - passed);
    return passed == opts_count ? 0 : 1;
}
