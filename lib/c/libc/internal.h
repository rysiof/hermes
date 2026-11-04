/* What the C half of the library calls in the Rust half, lib/c/src, by these names. */
#ifndef HERMES_LIBC_INTERNAL_H
#define HERMES_LIBC_INTERNAL_H

#include <stddef.h>
#include <sys/types.h>

struct mq_attr;
struct dirent;

__attribute__((__noreturn__)) void __hermes_exit(int status);
/* Writes all of it to the console as one message, which no other thread's output splits. */
void __hermes_console_write(const char *data, size_t length);
void __hermes_log_write(int level, const char *data, size_t length);

/* The variadic POSIX calls, which Rust can't define, with their optional argument made explicit. */
int __hermes_open(const char *path, int flags, mode_t mode);
int __hermes_fcntl(int fd, int command, long argument);
void *__hermes_sem_open(const char *name, int flags, mode_t mode, unsigned int value);
int __hermes_mq_open(const char *name, int flags, mode_t mode, const struct mq_attr *attr);

/* A directory's entries, one at a time: 0 for one, 1 at the end, or -1 and errno. */
int __hermes_dir_open(const char *path);
int __hermes_dir_read(int dir, size_t index, struct dirent *out);
int __hermes_dir_close(int dir);

#endif
