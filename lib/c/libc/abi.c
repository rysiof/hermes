/* The sizes of the C types that hold kernel objects, as C has them, which lib/c/src/sync.rs compares with
 * its own before main runs, and the checks of what can be checked at compile time. */
#include <hermes.h>
#include <pthread.h>
#include <semaphore.h>
#include <stddef.h>

const size_t __hermes_c_sizes[3] = {sizeof(pthread_mutex_t), sizeof(pthread_cond_t), sizeof(sem_t)};

_Static_assert(sizeof(hermes_mutex_t) == sizeof(pthread_mutex_t), "hermes_mutex_t is a pthread_mutex_t");
_Static_assert(sizeof(hermes_condvar_t) == sizeof(pthread_cond_t), "hermes_condvar_t is a pthread_cond_t");
_Static_assert(sizeof(hermes_sem_t) == sizeof(sem_t), "hermes_sem_t is a sem_t");
_Static_assert(sizeof(time_t) == 8, "time_t is 64 bits everywhere");
_Static_assert(sizeof(long) == sizeof(void *), "long is a pointer's size, as Rust's c_long is taken to be");
