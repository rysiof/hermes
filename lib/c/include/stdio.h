#ifndef _STDIO_H
#define _STDIO_H

#include <hermes/_cdefs.h>
#include <stdarg.h>
#include <stddef.h>
#include <sys/types.h>

__HERMES_BEGIN_DECLS

/* A stream over a file descriptor: the console's three, or a file's with POSIX_FILE_SYSTEM. Output to
 * the console goes out a whole call at a time, so threads' lines don't mix. */
typedef struct __hermes_file FILE;
typedef long fpos_t;

extern FILE *stdin;
extern FILE *stdout;
extern FILE *stderr;

#define EOF (-1)
#define BUFSIZ 256
#define FILENAME_MAX 256
#define FOPEN_MAX 16
#define L_tmpnam 16
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
#define _IOFBF 0
#define _IOLBF 1
#define _IONBF 2

int printf(const char *__restrict format, ...) __HERMES_PRINTF(1, 2);
int fprintf(FILE *__restrict stream, const char *__restrict format, ...) __HERMES_PRINTF(2, 3);
int dprintf(int fd, const char *__restrict format, ...) __HERMES_PRINTF(2, 3);
int sprintf(char *__restrict out, const char *__restrict format, ...) __HERMES_PRINTF(2, 3);
int snprintf(char *__restrict out, size_t size, const char *__restrict format, ...) __HERMES_PRINTF(3, 4);
int vprintf(const char *__restrict format, va_list args);
int vfprintf(FILE *__restrict stream, const char *__restrict format, va_list args);
int vdprintf(int fd, const char *__restrict format, va_list args);
int vsprintf(char *__restrict out, const char *__restrict format, va_list args);
int vsnprintf(char *__restrict out, size_t size, const char *__restrict format, va_list args);
int asprintf(char **out, const char *__restrict format, ...) __HERMES_PRINTF(2, 3);
int vasprintf(char **out, const char *__restrict format, va_list args);

int putchar(int c);
int puts(const char *s);
int fputc(int c, FILE *stream);
int putc(int c, FILE *stream);
int fputs(const char *__restrict s, FILE *__restrict stream);
size_t fwrite(const void *__restrict data, size_t size, size_t count, FILE *__restrict stream);
int getchar(void);
int fgetc(FILE *stream);
int getc(FILE *stream);
int ungetc(int c, FILE *stream);
char *fgets(char *__restrict s, int size, FILE *__restrict stream);
size_t fread(void *__restrict data, size_t size, size_t count, FILE *__restrict stream);
void perror(const char *s);

FILE *fopen(const char *__restrict path, const char *__restrict mode);
FILE *fdopen(int fd, const char *mode);
int fclose(FILE *stream);
int fflush(FILE *stream);
int fseek(FILE *stream, long offset, int whence);
long ftell(FILE *stream);
void rewind(FILE *stream);
int fgetpos(FILE *__restrict stream, fpos_t *__restrict pos);
int fsetpos(FILE *stream, const fpos_t *pos);
int feof(FILE *stream);
int ferror(FILE *stream);
void clearerr(FILE *stream);
int fileno(FILE *stream);
int setvbuf(FILE *__restrict stream, char *__restrict buf, int mode, size_t size);
void setbuf(FILE *__restrict stream, char *__restrict buf);
int remove(const char *path);
int rename(const char *from, const char *to);

int sscanf(const char *__restrict s, const char *__restrict format, ...);
int vsscanf(const char *__restrict s, const char *__restrict format, va_list args);

__HERMES_END_DECLS

#endif
