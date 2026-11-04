#ifndef _DIRENT_H
#define _DIRENT_H

#include <hermes/_cdefs.h>
#include <limits.h>
#include <sys/types.h>

#define DT_UNKNOWN 0
#define DT_DIR 4
#define DT_REG 8

struct dirent {
    ino_t d_ino;
    unsigned char d_type;
    char d_name[256];
};

/* What a directory held when it was opened, read from then on. */
typedef struct __hermes_dir DIR;

__HERMES_BEGIN_DECLS

DIR *opendir(const char *path);
struct dirent *readdir(DIR *dir);
int closedir(DIR *dir);
void rewinddir(DIR *dir);

__HERMES_END_DECLS

#endif
