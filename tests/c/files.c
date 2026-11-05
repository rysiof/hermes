/* POSIX's files, and stdio's streams on them, on a FAT RAM disk: descriptors, offsets, appending,
 * directories, renames, and what each refuses. */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <hermes.h>
#include <hermes/test.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static void descriptors_read_write_and_seek(void) {
    int fd = open("/ram/DATA.BIN", O_CREAT | O_RDWR | O_TRUNC, 0644);
    CHECK(fd >= 3);
    CHECK_EQ(write(fd, "hello, world", 12), 12);
    CHECK_EQ(lseek(fd, 0, SEEK_CUR), 12);
    CHECK_EQ(lseek(fd, 7, SEEK_SET), 7);
    char buffer[16] = {0};
    CHECK_EQ(read(fd, buffer, sizeof(buffer)), 5);
    CHECK_STR(buffer, "world");
    CHECK_EQ(read(fd, buffer, sizeof(buffer)), 0);
    CHECK_EQ(lseek(fd, -5, SEEK_END), 7);
    CHECK_EQ(write(fd, "WORLD", 5), 5);
    CHECK_EQ(lseek(fd, -1, SEEK_SET), -1);
    CHECK_EQ(errno, EINVAL);
    CHECK_EQ(lseek(fd, 0, 9), -1);
    CHECK_EQ(errno, EINVAL);
    struct stat st;
    CHECK_EQ(fstat(fd, &st), 0);
    CHECK(S_ISREG(st.st_mode));
    CHECK_EQ(st.st_size, 12);
    CHECK_EQ(fsync(fd), 0);
    CHECK_EQ(close(fd), 0);
    CHECK_EQ(close(fd), -1);
    CHECK_EQ(errno, EBADF);
    CHECK_EQ(read(fd, buffer, 1), -1);
    CHECK_EQ(errno, EBADF);

    fd = open("/ram/DATA.BIN", O_RDONLY);
    CHECK(fd >= 0);
    memset(buffer, 0, sizeof(buffer));
    CHECK_EQ(read(fd, buffer, 12), 12);
    CHECK_STR(buffer, "hello, WORLD");
    CHECK_EQ(write(fd, "x", 1), -1);
    CHECK_EQ(errno, EBADF);
    /* The kernel has a file open once at a time. */
    CHECK_EQ(open("/ram/DATA.BIN", O_RDONLY), -1);
    CHECK_EQ(errno, EBUSY);
    CHECK_EQ(close(fd), 0);
}

static void creating_and_appending(void) {
    CHECK_EQ(open("/ram/NONE.TXT", O_RDONLY), -1);
    CHECK_EQ(errno, ENOENT);
    int fd = open("/ram/LOG.TXT", O_CREAT | O_EXCL | O_WRONLY, 0644);
    CHECK(fd >= 0);
    CHECK_EQ(write(fd, "one\n", 4), 4);
    CHECK_EQ(close(fd), 0);
    CHECK_EQ(open("/ram/LOG.TXT", O_CREAT | O_EXCL | O_WRONLY, 0644), -1);
    CHECK_EQ(errno, EEXIST);
    fd = open("/ram/LOG.TXT", O_WRONLY | O_APPEND);
    CHECK(fd >= 0);
    CHECK_EQ(lseek(fd, 0, SEEK_SET), 0);
    CHECK_EQ(write(fd, "two\n", 4), 4);
    CHECK_EQ(close(fd), 0);
    struct stat st;
    CHECK_EQ(stat("/ram/LOG.TXT", &st), 0);
    CHECK_EQ(st.st_size, 8);
    /* Appending set afterwards, by fcntl, is appending too. */
    fd = open("/ram/LOG.TXT", O_WRONLY);
    CHECK_EQ(fcntl(fd, F_SETFL, O_APPEND), 0);
    CHECK(fcntl(fd, F_GETFL) & O_APPEND);
    CHECK_EQ(lseek(fd, 0, SEEK_SET), 0);
    CHECK_EQ(write(fd, "3\n", 2), 2);
    CHECK_EQ(close(fd), 0);
    CHECK_EQ(stat("/ram/LOG.TXT", &st), 0);
    CHECK_EQ(st.st_size, 10);
    fd = open("/ram/LOG.TXT", O_WRONLY | O_TRUNC);
    CHECK_EQ(close(fd), 0);
    CHECK_EQ(stat("/ram/LOG.TXT", &st), 0);
    CHECK_EQ(st.st_size, 0);
    CHECK_EQ(access("/ram/LOG.TXT", F_OK), 0);
    CHECK_EQ(unlink("/ram/LOG.TXT"), 0);
    CHECK_EQ(access("/ram/LOG.TXT", F_OK), -1);
    CHECK_EQ(errno, ENOENT);
}

static void directories(void) {
    CHECK_EQ(mkdir("/ram/SUB", 0755), 0);
    CHECK_EQ(mkdir("/ram/SUB", 0755), -1);
    CHECK_EQ(errno, EEXIST);
    for (int i = 0; i < 3; i++) {
        char name[32];
        snprintf(name, sizeof(name), "/ram/SUB/F%d.TXT", i);
        int fd = open(name, O_CREAT | O_WRONLY, 0644);
        CHECK(fd >= 0);
        CHECK_EQ(dprintf(fd, "file %d", i), 6);
        CHECK_EQ(close(fd), 0);
    }
    struct stat st;
    CHECK_EQ(stat("/ram/SUB", &st), 0);
    CHECK(S_ISDIR(st.st_mode));
    DIR *dir = opendir("/ram/SUB");
    CHECK(dir != NULL);
    int files = 0;
    struct dirent *entry;
    while ((entry = readdir(dir)) != NULL) {
        if (entry->d_type == DT_REG && strncmp(entry->d_name, "F", 1) == 0) {
            files++;
        }
    }
    CHECK_EQ(files, 3);
    rewinddir(dir);
    CHECK(readdir(dir) != NULL);
    CHECK_EQ(closedir(dir), 0);
    CHECK_EQ(rmdir("/ram/SUB"), -1);
    CHECK_EQ(errno, ENOTEMPTY);
    CHECK_EQ(unlink("/ram/SUB"), -1);
    CHECK_EQ(errno, EISDIR);
    CHECK_EQ(rename("/ram/SUB/F0.TXT", "/ram/MOVED.TXT"), 0);
    CHECK_EQ(stat("/ram/SUB/F0.TXT", &st), -1);
    CHECK_EQ(stat("/ram/MOVED.TXT", &st), 0);
    CHECK_EQ(st.st_size, 6);
    CHECK(opendir("/ram/NOWHERE") == NULL);
    CHECK_EQ(errno, ENOENT);
    CHECK(opendir("/elsewhere") == NULL);
}

static void streams(void) {
    FILE *f = fopen("/ram/STREAM.TXT", "w");
    CHECK(f != NULL);
    CHECK(fileno(f) >= 3);
    CHECK(fprintf(f, "line %d\n", 1) == 7);
    CHECK_EQ(fputs("line 2\n", f), 0);
    CHECK_EQ(fputc('!', f), '!');
    CHECK_EQ(fwrite("\nend\n", 1, 5, f), 5);
    CHECK_EQ(fclose(f), 0);

    f = fopen("/ram/STREAM.TXT", "r");
    CHECK(f != NULL);
    char line[32];
    CHECK(fgets(line, sizeof(line), f) != NULL);
    CHECK_STR(line, "line 1\n");
    CHECK(fgets(line, sizeof(line), f) != NULL);
    CHECK_STR(line, "line 2\n");
    CHECK_EQ(fgetc(f), '!');
    CHECK_EQ(ungetc('?', f), '?');
    CHECK_EQ(fgetc(f), '?');
    CHECK_EQ(ftell(f), 15);
    CHECK_EQ(fseek(f, 5, SEEK_SET), 0);
    CHECK_EQ(fgetc(f), '1');
    char rest[8] = {0};
    CHECK_EQ(fseek(f, -4, SEEK_END), 0);
    CHECK_EQ(fread(rest, 1, sizeof(rest), f), 4);
    CHECK_STR(rest, "end\n");
    CHECK(feof(f));
    CHECK(fgets(line, sizeof(line), f) == NULL);
    rewind(f);
    CHECK(!feof(f));
    CHECK_EQ(fclose(f), 0);
    CHECK(fopen("/ram/NONE.TXT", "r") == NULL);
    CHECK_EQ(errno, ENOENT);
    CHECK(fopen("/ram/STREAM.TXT", "z") == NULL);
    CHECK_EQ(errno, EINVAL);
    f = fopen("/ram/STREAM.TXT", "a+");
    CHECK(f != NULL);
    CHECK(fprintf(f, "more\n") == 5);
    CHECK_EQ(fclose(f), 0);
    struct stat st;
    CHECK_EQ(stat("/ram/STREAM.TXT", &st), 0);
    CHECK_EQ(st.st_size, 25);
    CHECK_EQ(remove("/ram/STREAM.TXT"), 0);
}

static void descriptors_run_out(void) {
    int fds[CONFIG_POSIX_OPEN_MAX];
    int opened = 0;
    for (;; opened++) {
        char name[32];
        snprintf(name, sizeof(name), "/ram/N%d.TXT", opened);
        int fd = open(name, O_CREAT | O_WRONLY, 0644);
        if (fd < 0) {
            CHECK_EQ(errno, EMFILE);
            break;
        }
        CHECK(opened < CONFIG_POSIX_OPEN_MAX);
        fds[opened] = fd;
    }
    /* All but the console's three, and the lowest free is the next one given. */
    CHECK_EQ(fds[0], 3);
    CHECK_EQ(fds[1], 4);
    CHECK_EQ(opened, CONFIG_POSIX_OPEN_MAX - 3);
    CHECK_EQ(close(fds[2]), 0);
    int again = open("/ram/N2.TXT", O_RDONLY);
    CHECK_EQ(again, fds[2]);
    for (int i = 0; i < opened; i++) {
        CHECK_EQ(close(fds[i]), 0);
    }
}

static const struct hermes_test_case cases[] = {
    HERMES_CASE(descriptors_read_write_and_seek),
    HERMES_CASE(creating_and_appending),
    HERMES_CASE(directories),
    HERMES_CASE(streams),
    HERMES_CASE(descriptors_run_out),
};

int main(void) {
    if (hermes_fs_mount_ram("ram", 256 * 1024) != 0) {
        printf("no RAM disk\n");
        return 1;
    }
    return hermes_test_run("c_files", cases, HERMES_CASES(cases));
}
