/* <stdio.h>: streams over file descriptors, and the printf family over eyalroz/printf's vfctprintf. A
 * stream doesn't buffer: what a call writes goes to its descriptor before it returns, which for the console
 * is one message per call, up to a buffer's worth, so that threads' lines don't interleave. */
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <printf/printf.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "internal.h"

struct __hermes_file {
    int fd;
    int error;
    int eof;
    int pushed_back;
    int in_use;
};

#define STREAMS 16
static struct __hermes_file streams[STREAMS] = {
    {.fd = 0, .pushed_back = EOF, .in_use = 1},
    {.fd = 1, .pushed_back = EOF, .in_use = 1},
    {.fd = 2, .pushed_back = EOF, .in_use = 1},
};
FILE *stdin = &streams[0];
FILE *stdout = &streams[1];
FILE *stderr = &streams[2];

/* What eyalroz/printf's own printf_ writes with, which nothing here calls: the library needs it defined. */
void putchar_(char c) { __hermes_console_write(&c, 1); }

/* Formatted output, gathered into a buffer and written out a buffer at a time. */
struct sink {
    int fd;
    char buffer[128];
    size_t used;
    int failed;
};

static void sink_flush(struct sink *sink) {
    if (sink->used > 0 && !sink->failed) {
        const char *p = sink->buffer;
        size_t left = sink->used;
        while (left > 0) {
            ssize_t n = write(sink->fd, p, left);
            if (n <= 0) {
                sink->failed = 1;
                break;
            }
            p += n;
            left -= (size_t)n;
        }
    }
    sink->used = 0;
}

static void sink_put(char c, void *arg) {
    struct sink *sink = arg;
    sink->buffer[sink->used++] = c;
    if (sink->used == sizeof(sink->buffer)) {
        sink_flush(sink);
    }
}

int vdprintf(int fd, const char *restrict format, va_list args) {
    struct sink sink = {.fd = fd};
    int n = vfctprintf(sink_put, &sink, format, args);
    sink_flush(&sink);
    return sink.failed ? -1 : n;
}

int vfprintf(FILE *restrict stream, const char *restrict format, va_list args) {
    int n = vdprintf(stream->fd, format, args);
    if (n < 0) {
        stream->error = 1;
    }
    return n;
}

int vprintf(const char *restrict format, va_list args) { return vfprintf(stdout, format, args); }

int printf(const char *restrict format, ...) {
    va_list args;
    va_start(args, format);
    int n = vprintf(format, args);
    va_end(args);
    return n;
}

int fprintf(FILE *restrict stream, const char *restrict format, ...) {
    va_list args;
    va_start(args, format);
    int n = vfprintf(stream, format, args);
    va_end(args);
    return n;
}

int dprintf(int fd, const char *restrict format, ...) {
    va_list args;
    va_start(args, format);
    int n = vdprintf(fd, format, args);
    va_end(args);
    return n;
}

int vsnprintf(char *restrict out, size_t size, const char *restrict format, va_list args) {
    return vsnprintf_(out, size, format, args);
}

int vsprintf(char *restrict out, const char *restrict format, va_list args) { return vsprintf_(out, format, args); }

int snprintf(char *restrict out, size_t size, const char *restrict format, ...) {
    va_list args;
    va_start(args, format);
    int n = vsnprintf_(out, size, format, args);
    va_end(args);
    return n;
}

int sprintf(char *restrict out, const char *restrict format, ...) {
    va_list args;
    va_start(args, format);
    int n = vsprintf_(out, format, args);
    va_end(args);
    return n;
}

int vasprintf(char **out, const char *restrict format, va_list args) {
    va_list again;
    va_copy(again, args);
    int n = vsnprintf_(NULL, 0, format, args);
    *out = n < 0 ? NULL : malloc((size_t)n + 1);
    if (*out == NULL) {
        va_end(again);
        return -1;
    }
    vsnprintf_(*out, (size_t)n + 1, format, again);
    va_end(again);
    return n;
}

int asprintf(char **out, const char *restrict format, ...) {
    va_list args;
    va_start(args, format);
    int n = vasprintf(out, format, args);
    va_end(args);
    return n;
}

size_t fwrite(const void *restrict data, size_t size, size_t count, FILE *restrict stream) {
    size_t total = size * count, done = 0;
    while (done < total) {
        ssize_t n = write(stream->fd, (const char *)data + done, total - done);
        if (n <= 0) {
            stream->error = 1;
            break;
        }
        done += (size_t)n;
    }
    return size == 0 ? 0 : done / size;
}

int fputs(const char *restrict s, FILE *restrict stream) {
    size_t n = strlen(s);
    return fwrite(s, 1, n, stream) == n ? 0 : EOF;
}

int puts(const char *s) {
    /* One write, so that the line and its end aren't split by another thread's. */
    struct sink sink = {.fd = 1};
    for (; *s != '\0'; s++) {
        sink_put(*s, &sink);
    }
    sink_put('\n', &sink);
    sink_flush(&sink);
    return sink.failed ? EOF : 0;
}

int fputc(int c, FILE *stream) {
    unsigned char byte = (unsigned char)c;
    return fwrite(&byte, 1, 1, stream) == 1 ? byte : EOF;
}

int putc(int c, FILE *stream) { return fputc(c, stream); }
int putchar(int c) { return fputc(c, stdout); }

int fgetc(FILE *stream) {
    if (stream->pushed_back != EOF) {
        int c = stream->pushed_back;
        stream->pushed_back = EOF;
        return c;
    }
    unsigned char byte;
    ssize_t n = read(stream->fd, &byte, 1);
    if (n == 1) {
        return byte;
    }
    if (n == 0) {
        stream->eof = 1;
    } else {
        stream->error = 1;
    }
    return EOF;
}

int getc(FILE *stream) { return fgetc(stream); }
int getchar(void) { return fgetc(stdin); }

int ungetc(int c, FILE *stream) {
    if (c == EOF || stream->pushed_back != EOF) {
        return EOF;
    }
    stream->pushed_back = (unsigned char)c;
    stream->eof = 0;
    return (unsigned char)c;
}

char *fgets(char *restrict s, int size, FILE *restrict stream) {
    int n = 0;
    while (n < size - 1) {
        int c = fgetc(stream);
        if (c == EOF) {
            break;
        }
        s[n++] = (char)c;
        if (c == '\n') {
            break;
        }
    }
    if (n == 0 || size <= 0) {
        return NULL;
    }
    s[n] = '\0';
    return s;
}

size_t fread(void *restrict data, size_t size, size_t count, FILE *restrict stream) {
    size_t total = size * count, done = 0;
    unsigned char *out = data;
    if (total > 0 && stream->pushed_back != EOF) {
        out[done++] = (unsigned char)stream->pushed_back;
        stream->pushed_back = EOF;
    }
    while (done < total) {
        ssize_t n = read(stream->fd, out + done, total - done);
        if (n == 0) {
            stream->eof = 1;
            break;
        }
        if (n < 0) {
            stream->error = 1;
            break;
        }
        done += (size_t)n;
    }
    return size == 0 ? 0 : done / size;
}

void perror(const char *s) {
    int error = errno;
    if (s != NULL && *s != '\0') {
        fprintf(stderr, "%s: %s\n", s, strerror(error));
    } else {
        fprintf(stderr, "%s\n", strerror(error));
    }
}

static int mode_flags(const char *mode) {
    int flags;
    switch (mode[0]) {
    case 'r':
        flags = O_RDONLY;
        break;
    case 'w':
        flags = O_WRONLY | O_CREAT | O_TRUNC;
        break;
    case 'a':
        flags = O_WRONLY | O_CREAT | O_APPEND;
        break;
    default:
        return -1;
    }
    if (strchr(mode, '+') != NULL) {
        flags = (flags & ~O_ACCMODE) | O_RDWR;
    }
    if (strchr(mode, 'x') != NULL) {
        flags |= O_EXCL;
    }
    return flags;
}

FILE *fdopen(int fd, const char *mode) {
    if (mode_flags(mode) < 0) {
        errno = EINVAL;
        return NULL;
    }
    for (int i = 3; i < STREAMS; i++) {
        if (!streams[i].in_use) {
            streams[i] = (struct __hermes_file){.fd = fd, .pushed_back = EOF, .in_use = 1};
            return &streams[i];
        }
    }
    errno = EMFILE;
    return NULL;
}

FILE *fopen(const char *restrict path, const char *restrict mode) {
    int flags = mode_flags(mode);
    if (flags < 0) {
        errno = EINVAL;
        return NULL;
    }
    int fd = open(path, flags, 0666);
    if (fd < 0) {
        return NULL;
    }
    FILE *stream = fdopen(fd, mode);
    if (stream == NULL) {
        close(fd);
    }
    return stream;
}

int fclose(FILE *stream) {
    int result = 0;
    if (stream->fd > 2) {
        result = close(stream->fd);
    }
    if (stream >= &streams[3]) {
        stream->in_use = 0;
    }
    return result == 0 ? 0 : EOF;
}

/* Nothing's ever held back, but a file's own buffers in the kernel may be. */
int fflush(FILE *stream) {
    if (stream != NULL && stream->fd > 2) {
        fsync(stream->fd);
    }
    return 0;
}

int fseek(FILE *stream, long offset, int whence) {
    if (lseek(stream->fd, offset, whence) < 0) {
        return -1;
    }
    stream->pushed_back = EOF;
    stream->eof = 0;
    return 0;
}

long ftell(FILE *stream) {
    off_t at = lseek(stream->fd, 0, SEEK_CUR);
    if (at >= 0 && stream->pushed_back != EOF) {
        at--;
    }
    return at;
}

void rewind(FILE *stream) {
    fseek(stream, 0, SEEK_SET);
    stream->error = 0;
}

int fgetpos(FILE *restrict stream, fpos_t *restrict pos) {
    long at = ftell(stream);
    if (at < 0) {
        return -1;
    }
    *pos = at;
    return 0;
}

int fsetpos(FILE *stream, const fpos_t *pos) { return fseek(stream, *pos, SEEK_SET); }
int feof(FILE *stream) { return stream->eof; }
int ferror(FILE *stream) { return stream->error; }
void clearerr(FILE *stream) { stream->eof = stream->error = 0; }
int fileno(FILE *stream) { return stream->fd; }

int setvbuf(FILE *restrict stream, char *restrict buf, int mode, size_t size) {
    (void)stream;
    (void)buf;
    (void)mode;
    (void)size;
    return 0;
}

void setbuf(FILE *restrict stream, char *restrict buf) { setvbuf(stream, buf, buf ? _IOFBF : _IONBF, BUFSIZ); }

int remove(const char *path) {
    if (unlink(path) == 0) {
        return 0;
    }
    return rmdir(path);
}

/* sscanf: whitespace, literal characters, and %d %i %u %o %x %X %c %s %[ %n %p %f %e %g %%, with widths, `*`
 * and the hh, h, l, ll, j, z and t lengths. */
static int store_integer(va_list *args, int length, unsigned long long value) {
    switch (length) {
    case -2:
        *va_arg(*args, signed char *) = (signed char)value;
        break;
    case -1:
        *va_arg(*args, short *) = (short)value;
        break;
    case 1:
        *va_arg(*args, long *) = (long)value;
        break;
    case 2:
        *va_arg(*args, long long *) = (long long)value;
        break;
    case 3:
        *va_arg(*args, size_t *) = (size_t)value;
        break;
    default:
        *va_arg(*args, int *) = (int)value;
        break;
    }
    return 1;
}

int vsscanf(const char *restrict s, const char *restrict format, va_list args_in) {
    va_list args;
    va_copy(args, args_in);
    const char *start = s;
    int assigned = 0;
    for (const char *f = format; *f != '\0'; f++) {
        if (isspace((unsigned char)*f)) {
            while (isspace((unsigned char)*s)) {
                s++;
            }
            continue;
        }
        if (*f != '%' || f[1] == '%') {
            if (*f == '%') {
                f++;
            }
            if (*s != *f) {
                break;
            }
            s++;
            continue;
        }
        f++;
        int suppress = 0, width = 0, length = 0;
        if (*f == '*') {
            suppress = 1;
            f++;
        }
        while (isdigit((unsigned char)*f)) {
            width = width * 10 + (*f++ - '0');
        }
        for (;; f++) {
            if (*f == 'h') {
                length--;
            } else if (*f == 'l') {
                length++;
            } else if (*f == 'z' || *f == 't') {
                length = 3;
            } else if (*f == 'j' || *f == 'L' || *f == 'q') {
                length = 2;
            } else {
                break;
            }
        }
        char conversion = *f;
        if (conversion == 'n') {
            if (!suppress) {
                store_integer(&args, length, (unsigned long long)(s - start));
            }
            continue;
        }
        if (conversion != 'c' && conversion != '[') {
            while (isspace((unsigned char)*s)) {
                s++;
            }
        }
        if (*s == '\0') {
            break;
        }
        /* The field, bounded by its width, as a string of its own. */
        char field[64];
        size_t limit = width > 0 && (size_t)width < sizeof(field) ? (size_t)width : sizeof(field) - 1;
        if (conversion == 'c') {
            size_t n = width > 0 ? (size_t)width : 1;
            char *out = suppress ? NULL : va_arg(args, char *);
            for (size_t i = 0; i < n; i++, s++) {
                if (*s == '\0') {
                    goto done;
                }
                if (out != NULL) {
                    out[i] = *s;
                }
            }
            assigned += !suppress;
            continue;
        }
        if (conversion == 's' || conversion == '[') {
            int negate = 0;
            const char *set = NULL, *set_end = NULL;
            if (conversion == '[') {
                f++;
                if (*f == '^') {
                    negate = 1;
                    f++;
                }
                set = f;
                if (*f == ']') {
                    f++;
                }
                while (*f != '\0' && *f != ']') {
                    f++;
                }
                set_end = f;
            }
            char *out = suppress ? NULL : va_arg(args, char *);
            size_t n = 0, most = width > 0 ? (size_t)width : (size_t)-1;
            while (*s != '\0' && n < most) {
                int in;
                if (conversion == 's') {
                    in = !isspace((unsigned char)*s);
                } else {
                    in = memchr(set, *s, (size_t)(set_end - set)) != NULL;
                    in ^= negate;
                }
                if (!in) {
                    break;
                }
                if (out != NULL) {
                    out[n] = *s;
                }
                n++;
                s++;
            }
            if (n == 0) {
                break;
            }
            if (out != NULL) {
                out[n] = '\0';
                assigned++;
            }
            continue;
        }
        size_t n = 0;
        while (n < limit && s[n] != '\0' && !isspace((unsigned char)s[n])) {
            field[n] = s[n];
            n++;
        }
        field[n] = '\0';
        char *end;
        if (conversion == 'f' || conversion == 'e' || conversion == 'g' || conversion == 'E' || conversion == 'G' || conversion == 'a') {
            double value = strtod(field, &end);
            if (end == field) {
                break;
            }
            if (!suppress) {
                if (length >= 1) {
                    *va_arg(args, double *) = value;
                } else {
                    *va_arg(args, float *) = (float)value;
                }
                assigned++;
            }
        } else {
            int base = conversion == 'd' || conversion == 'u' ? 10 : conversion == 'o' ? 8 : conversion == 'x' || conversion == 'X' || conversion == 'p' ? 16 : 0;
            unsigned long long value;
            if (conversion == 'd' || conversion == 'i') {
                value = (unsigned long long)strtoll(field, &end, base);
            } else if (conversion == 'u' || conversion == 'o' || conversion == 'x' || conversion == 'X' || conversion == 'p') {
                value = strtoull(field, &end, base);
            } else {
                break;
            }
            if (end == field) {
                break;
            }
            if (!suppress) {
                if (conversion == 'p') {
                    *va_arg(args, void **) = (void *)(uintptr_t)value;
                    assigned++;
                } else {
                    assigned += store_integer(&args, length, value);
                }
            }
        }
        s += end - field;
    }
done:
    va_end(args);
    return assigned == 0 && *s == '\0' && s == start ? EOF : assigned;
}

int sscanf(const char *restrict s, const char *restrict format, ...) {
    va_list args;
    va_start(args, format);
    int n = vsscanf(s, format, args);
    va_end(args);
    return n;
}
