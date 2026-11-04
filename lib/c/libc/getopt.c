/* POSIX's getopt: short options, values joined or in the next argument, and "--" to end them. */
#include <stdio.h>
#include <string.h>
#include <unistd.h>

char *optarg;
int optind = 1, opterr = 1, optopt;
static int within;

int getopt(int argc, char *const argv[], const char *options) {
    if (within == 0) {
        if (optind >= argc || argv[optind] == NULL || argv[optind][0] != '-' || argv[optind][1] == '\0') {
            return -1;
        }
        if (strcmp(argv[optind], "--") == 0) {
            optind++;
            return -1;
        }
        within = 1;
    }
    const char *word = argv[optind];
    int c = (unsigned char)word[within++];
    const char *spec = c == ':' ? NULL : strchr(options, c);
    int quiet = options[0] == ':';
    if (spec == NULL) {
        optopt = c;
        if (word[within] == '\0') {
            optind++;
            within = 0;
        }
        if (opterr && !quiet) {
            fprintf(stderr, "%s: unknown option -%c\n", argv[0], c);
        }
        return '?';
    }
    if (spec[1] == ':') {
        if (word[within] != '\0') {
            optarg = (char *)word + within;
            optind++;
        } else if (optind + 1 < argc) {
            optarg = argv[optind + 1];
            optind += 2;
        } else {
            optopt = c;
            optind++;
            within = 0;
            if (opterr && !quiet) {
                fprintf(stderr, "%s: -%c needs a value\n", argv[0], c);
            }
            return quiet ? ':' : '?';
        }
        within = 0;
        return c;
    }
    if (word[within] == '\0') {
        optind++;
        within = 0;
    }
    return c;
}
