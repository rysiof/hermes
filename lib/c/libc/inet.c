/* <arpa/inet.h>'s conversions, as RFC 4291 and RFC 5952 write IPv6 addresses. */
#include <arpa/inet.h>
#include <ctype.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>

const struct in6_addr in6addr_any = IN6ADDR_ANY_INIT;
const struct in6_addr in6addr_loopback = IN6ADDR_LOOPBACK_INIT;

/* Four decimal parts, each 0 to 255, with no leading zeros, as inet_pton has them. */
static int parse_ipv4(const char *text, unsigned char out[4]) {
    for (int part = 0; part < 4; part++) {
        if (!isdigit((unsigned char)*text)) {
            return 0;
        }
        unsigned value = 0;
        const char *start = text;
        while (isdigit((unsigned char)*text)) {
            value = value * 10 + (unsigned)(*text++ - '0');
            if (value > 255 || (text - start > 1 && *start == '0')) {
                return 0;
            }
        }
        out[part] = (unsigned char)value;
        if (part < 3 && *text++ != '.') {
            return 0;
        }
    }
    return *text == '\0';
}

static int hex_value(int c) {
    if (isdigit(c)) {
        return c - '0';
    }
    c = tolower(c);
    return c >= 'a' && c <= 'f' ? c - 'a' + 10 : -1;
}

static int parse_ipv6(const char *text, unsigned char out[16]) {
    unsigned short groups[8];
    int count = 0, gap = -1;
    if (text[0] == ':' && text[1] == ':') {
        gap = 0;
        text += 2;
        if (*text == '\0') {
            memset(out, 0, 16);
            return 1;
        }
    }
    while (*text != '\0') {
        if (count == 8) {
            return 0;
        }
        /* An IPv4 address as the last 32 bits. */
        if (strchr(text, '.') != NULL && strchr(text, ':') == NULL) {
            unsigned char v4[4];
            if (count > 6 || !parse_ipv4(text, v4)) {
                return 0;
            }
            groups[count++] = (unsigned short)(v4[0] << 8 | v4[1]);
            groups[count++] = (unsigned short)(v4[2] << 8 | v4[3]);
            break;
        }
        unsigned value = 0;
        int digits = 0;
        while (hex_value((unsigned char)*text) >= 0) {
            value = value << 4 | (unsigned)hex_value((unsigned char)*text++);
            if (++digits > 4) {
                return 0;
            }
        }
        if (digits == 0) {
            return 0;
        }
        groups[count++] = (unsigned short)value;
        if (*text == ':') {
            text++;
            if (*text == ':') {
                if (gap >= 0) {
                    return 0;
                }
                gap = count;
                text++;
            } else if (*text == '\0') {
                return 0;
            }
        } else if (*text != '\0') {
            return 0;
        }
    }
    if (gap < 0 ? count != 8 : count == 8) {
        return 0;
    }
    int filled = 0;
    for (int i = 0; i < 8; i++) {
        unsigned short value;
        if (gap >= 0 && i >= gap && i < gap + (8 - count)) {
            value = 0;
        } else {
            value = groups[filled++];
        }
        out[2 * i] = (unsigned char)(value >> 8);
        out[2 * i + 1] = (unsigned char)value;
    }
    return 1;
}

int inet_pton(int family, const char *restrict text, void *restrict out) {
    if (family == AF_INET) {
        return parse_ipv4(text, out);
    }
    if (family == AF_INET6) {
        return parse_ipv6(text, out);
    }
    errno = EAFNOSUPPORT;
    return -1;
}

const char *inet_ntop(int family, const void *restrict address, char *restrict out, socklen_t size) {
    char text[INET6_ADDRSTRLEN];
    const unsigned char *a = address;
    if (family == AF_INET) {
        snprintf(text, sizeof(text), "%u.%u.%u.%u", a[0], a[1], a[2], a[3]);
    } else if (family == AF_INET6) {
        /* The longest run of two or more zero groups, the first if there's a tie, becomes "::". */
        int best = -1, best_length = 1;
        for (int i = 0; i < 8;) {
            int j = i;
            while (j < 8 && a[2 * j] == 0 && a[2 * j + 1] == 0) {
                j++;
            }
            if (j - i > best_length) {
                best = i;
                best_length = j - i;
            }
            i = j == i ? i + 1 : j;
        }
        char *p = text;
        for (int i = 0; i < 8; i++) {
            if (i == best) {
                *p++ = ':';
                if (i == 0) {
                    *p++ = ':';
                }
                i += best_length - 1;
                continue;
            }
            p += sprintf(p, "%x", (unsigned)(a[2 * i] << 8 | a[2 * i + 1]));
            if (i < 7) {
                *p++ = ':';
            }
        }
        *p = '\0';
    } else {
        errno = EAFNOSUPPORT;
        return NULL;
    }
    if (strlen(text) + 1 > size) {
        errno = ENOSPC;
        return NULL;
    }
    strcpy(out, text);
    return out;
}

int inet_aton(const char *text, struct in_addr *out) {
    return inet_pton(AF_INET, text, &out->s_addr) == 1;
}

in_addr_t inet_addr(const char *text) {
    struct in_addr address;
    return inet_aton(text, &address) ? address.s_addr : INADDR_NONE;
}

char *inet_ntoa(struct in_addr address) {
    static char text[INET_ADDRSTRLEN];
    inet_ntop(AF_INET, &address.s_addr, text, sizeof(text));
    return text;
}
