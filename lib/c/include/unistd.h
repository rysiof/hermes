#ifndef _UNISTD_H
#define _UNISTD_H

#include <hermes/_cdefs.h>
#include <stddef.h>
#include <sys/types.h>

/* What's here, for code that looks before it uses it, as the Open POSIX Test Suite does. */
#define _POSIX_VERSION 200809L
#ifdef CONFIG_POSIX_THREADS
#define _POSIX_THREADS 200809L
#define _POSIX_THREAD_ATTR_STACKSIZE 200809L
#define _POSIX_THREAD_ATTR_STACKADDR 200809L
#define _POSIX_THREAD_PRIORITY_SCHEDULING 200809L
#define _POSIX_THREAD_PRIO_INHERIT 200809L
#define _POSIX_THREAD_SAFE_FUNCTIONS 200809L
#define _POSIX_BARRIERS 200809L
#define _POSIX_READER_WRITER_LOCKS 200809L
#define _POSIX_SPIN_LOCKS 200809L
#define _POSIX_TIMEOUTS 200809L
#endif
#ifdef CONFIG_POSIX_SEMAPHORES
#define _POSIX_SEMAPHORES 200809L
#endif
#ifdef CONFIG_POSIX_CLOCK
#define _POSIX_MONOTONIC_CLOCK 200809L
#define _POSIX_CLOCK_SELECTION 200809L
#endif
#ifdef CONFIG_POSIX_TIMERS
#define _POSIX_TIMERS 200809L
#endif
#ifdef CONFIG_POSIX_MESSAGE_PASSING
#define _POSIX_MESSAGE_PASSING 200809L
#endif
/* Not here: processes, signals, shared memory, mapped files, asynchronous I/O, cancellation, CPU-time
 * clocks and process scheduling. */
#define _POSIX_ASYNCHRONOUS_IO (-1)
#define _POSIX_CPUTIME (-1)
#define _POSIX_THREAD_CPUTIME (-1)
#define _POSIX_SHARED_MEMORY_OBJECTS (-1)
#define _POSIX_MAPPED_FILES (-1)
#define _POSIX_REALTIME_SIGNALS (-1)
#define _POSIX_THREAD_PROCESS_SHARED (-1)
#define _POSIX_THREAD_PRIO_PROTECT (-1)
#define _POSIX_THREAD_SPORADIC_SERVER (-1)
#define _POSIX_SPAWN (-1)

#define STDIN_FILENO 0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2

#define F_OK 0
#define X_OK 1
#define W_OK 2
#define R_OK 4

#define _SC_ARG_MAX 0
#define _SC_CLK_TCK 2
#define _SC_OPEN_MAX 4
#define _SC_PAGESIZE 30
#define _SC_PAGE_SIZE _SC_PAGESIZE
#define _SC_NPROCESSORS_CONF 83
#define _SC_NPROCESSORS_ONLN 84
#define _SC_THREAD_KEYS_MAX 74
#define _SC_THREAD_STACK_MIN 75
#define _SC_THREAD_THREADS_MAX 76
#define _SC_SEM_NSEMS_MAX 32
#define _SC_SEM_VALUE_MAX 33
#define _SC_TIMER_MAX 35
#define _SC_MQ_OPEN_MAX 27
#define _SC_MQ_PRIO_MAX 28
#define _SC_VERSION 29
#define _SC_THREADS 67
#define _SC_TIMERS 11
#define _SC_SEMAPHORES 21
#define _SC_MONOTONIC_CLOCK 149
#define _SC_MESSAGE_PASSING 20

__HERMES_BEGIN_DECLS

ssize_t read(int fd, void *buffer, size_t count);
ssize_t write(int fd, const void *data, size_t count);
int close(int fd);
off_t lseek(int fd, off_t offset, int whence);
int fsync(int fd);
int ftruncate(int fd, off_t length);
int unlink(const char *path);
int rmdir(const char *path);
int access(const char *path, int mode);
int isatty(int fd);
int dup(int fd);
int dup2(int fd, int to);
char *getcwd(char *buffer, size_t size);

unsigned int sleep(unsigned int seconds);
int usleep(useconds_t us);
long sysconf(int name);
pid_t getpid(void);
pid_t getppid(void);
int getpagesize(void);
int gethostname(char *name, size_t length);

/* getopt, after POSIX's, on the kernel's own parser's rules. */
extern char *optarg;
extern int optind, opterr, optopt;
int getopt(int argc, char *const argv[], const char *options);

__HERMES_END_DECLS

#endif
