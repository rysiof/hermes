/* <time.h>'s calendar, in UTC, which is the only zone. The clocks are lib/c/src/posix/clock.rs. */
#include <stdio.h>
#include <string.h>
#include <time.h>


/* Days since 1970-01-01 of a proleptic Gregorian date, by Howard Hinnant's days_from_civil. */
static long long days_from_civil(long long y, unsigned m, unsigned d) {
    y -= m <= 2;
    long long era = (y >= 0 ? y : y - 399) / 400;
    unsigned yoe = (unsigned)(y - era * 400);
    unsigned doy = (153 * (m + (m > 2 ? -3 : 9)) + 2) / 5 + d - 1;
    unsigned doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    return era * 146097 + (long long)doe - 719468;
}

struct tm *gmtime_r(const time_t *restrict t, struct tm *restrict out) {
    long long seconds = *t;
    long long days = seconds / 86400;
    long long rest = seconds % 86400;
    if (rest < 0) {
        rest += 86400;
        days--;
    }
    out->tm_hour = (int)(rest / 3600);
    out->tm_min = (int)(rest / 60 % 60);
    out->tm_sec = (int)(rest % 60);
    out->tm_wday = (int)((days % 7 + 11) % 7);
    /* civil_from_days, the inverse of the above. */
    long long z = days + 719468;
    long long era = (z >= 0 ? z : z - 146096) / 146097;
    unsigned doe = (unsigned)(z - era * 146097);
    unsigned yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    long long y = (long long)yoe + era * 400;
    unsigned doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    unsigned mp = (5 * doy + 2) / 153;
    unsigned d = doy - (153 * mp + 2) / 5 + 1;
    unsigned m = mp < 10 ? mp + 3 : mp - 9;
    y += m <= 2;
    out->tm_year = (int)(y - 1900);
    out->tm_mon = (int)m - 1;
    out->tm_mday = (int)d;
    out->tm_yday = (int)(days - days_from_civil(y, 1, 1));
    out->tm_isdst = 0;
    return out;
}

struct tm *gmtime(const time_t *t) {
    static struct tm result;
    return gmtime_r(t, &result);
}

struct tm *localtime_r(const time_t *restrict t, struct tm *restrict out) { return gmtime_r(t, out); }
struct tm *localtime(const time_t *t) { return gmtime(t); }

time_t timegm(struct tm *tm) {
    /* Out of range fields carry, as mktime has them do. */
    long long year = 1900LL + tm->tm_year + tm->tm_mon / 12;
    int mon = tm->tm_mon % 12;
    if (mon < 0) {
        mon += 12;
        year--;
    }
    long long days = days_from_civil(year, (unsigned)mon + 1, 1) + tm->tm_mday - 1;
    time_t t = days * 86400 + tm->tm_hour * 3600LL + tm->tm_min * 60LL + tm->tm_sec;
    gmtime_r(&t, tm);
    return t;
}

time_t mktime(struct tm *tm) { return timegm(tm); }

double difftime(time_t end, time_t start) { return (double)(end - start); }

static const char days[7][4] = {"Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"};
static const char months[12][4] = {"Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"};
static const char *const day_names[7] = {"Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"};
static const char *const month_names[12] = {"January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"};

char *asctime_r(const struct tm *restrict tm, char *restrict out) {
    snprintf(out, 26, "%.3s %.3s%3d %.2d:%.2d:%.2d %d\n", days[tm->tm_wday % 7], months[tm->tm_mon % 12], tm->tm_mday, tm->tm_hour, tm->tm_min, tm->tm_sec, 1900 + tm->tm_year);
    return out;
}

char *asctime(const struct tm *tm) {
    static char result[26];
    return asctime_r(tm, result);
}

char *ctime_r(const time_t *t, char *out) {
    struct tm tm;
    return asctime_r(gmtime_r(t, &tm), out);
}

char *ctime(const time_t *t) {
    static char result[26];
    return ctime_r(t, result);
}

size_t strftime(char *restrict out, size_t size, const char *restrict format, const struct tm *restrict tm) {
    size_t n = 0;
    char field[32];
    for (const char *f = format; *f != '\0'; f++) {
        const char *text = field;
        if (*f != '%') {
            field[0] = *f;
            field[1] = '\0';
        } else {
            switch (*++f) {
            case 'a': text = days[tm->tm_wday % 7]; break;
            case 'A': text = day_names[tm->tm_wday % 7]; break;
            case 'b':
            case 'h': text = months[tm->tm_mon % 12]; break;
            case 'B': text = month_names[tm->tm_mon % 12]; break;
            case 'c': asctime_r(tm, field); field[24] = '\0'; break;
            case 'C': snprintf(field, sizeof(field), "%02d", (1900 + tm->tm_year) / 100); break;
            case 'd': snprintf(field, sizeof(field), "%02d", tm->tm_mday); break;
            case 'D': snprintf(field, sizeof(field), "%02d/%02d/%02d", tm->tm_mon + 1, tm->tm_mday, tm->tm_year % 100); break;
            case 'e': snprintf(field, sizeof(field), "%2d", tm->tm_mday); break;
            case 'F': snprintf(field, sizeof(field), "%d-%02d-%02d", 1900 + tm->tm_year, tm->tm_mon + 1, tm->tm_mday); break;
            case 'H': snprintf(field, sizeof(field), "%02d", tm->tm_hour); break;
            case 'I': snprintf(field, sizeof(field), "%02d", tm->tm_hour % 12 ? tm->tm_hour % 12 : 12); break;
            case 'j': snprintf(field, sizeof(field), "%03d", tm->tm_yday + 1); break;
            case 'm': snprintf(field, sizeof(field), "%02d", tm->tm_mon + 1); break;
            case 'M': snprintf(field, sizeof(field), "%02d", tm->tm_min); break;
            case 'n': text = "\n"; break;
            case 'p': text = tm->tm_hour < 12 ? "AM" : "PM"; break;
            case 'R': snprintf(field, sizeof(field), "%02d:%02d", tm->tm_hour, tm->tm_min); break;
            case 'S': snprintf(field, sizeof(field), "%02d", tm->tm_sec); break;
            case 't': text = "\t"; break;
            case 'T': snprintf(field, sizeof(field), "%02d:%02d:%02d", tm->tm_hour, tm->tm_min, tm->tm_sec); break;
            case 'u': snprintf(field, sizeof(field), "%d", tm->tm_wday ? tm->tm_wday : 7); break;
            case 'w': snprintf(field, sizeof(field), "%d", tm->tm_wday); break;
            case 'y': snprintf(field, sizeof(field), "%02d", tm->tm_year % 100); break;
            case 'Y': snprintf(field, sizeof(field), "%d", 1900 + tm->tm_year); break;
            case 'z': text = "+0000"; break;
            case 'Z': text = "UTC"; break;
            case '%': text = "%"; break;
            default: return 0;
            }
        }
        size_t length = strlen(text);
        if (n + length >= size) {
            return 0;
        }
        memcpy(out + n, text, length);
        n += length;
    }
    out[n] = '\0';
    return n;
}
