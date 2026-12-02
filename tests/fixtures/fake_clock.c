/*
 * A minimal fake wall clock for the test suite, used where libfaketime is not
 * installed. It reads FAKETIME in libfaketime's "@YYYY-MM-DD HH:MM:SS" form
 * (start at that UTC time, then run) and shifts CLOCK_REALTIME, gettimeofday
 * and time by a fixed offset. Monotonic clocks are left alone, as libfaketime
 * does with DONT_FAKE_MONOTONIC=1. Anything else in FAKETIME is ignored.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/time.h>
#include <time.h>

static long long offset_s;
static int ready;
static int (*real_clock_gettime)(clockid_t, struct timespec *);

static void init(void) {
    if (ready) return;
    real_clock_gettime = (int (*)(clockid_t, struct timespec *))dlsym(RTLD_NEXT, "clock_gettime");
    const char *spec = getenv("FAKETIME");
    struct tm tm = {0};
    if (spec && spec[0] == '@' &&
        sscanf(spec + 1, "%d-%d-%d %d:%d:%d", &tm.tm_year, &tm.tm_mon, &tm.tm_mday,
               &tm.tm_hour, &tm.tm_min, &tm.tm_sec) == 6) {
        tm.tm_year -= 1900;
        tm.tm_mon -= 1;
        struct timespec now;
        real_clock_gettime(CLOCK_REALTIME, &now);
        offset_s = (long long)timegm(&tm) - (long long)now.tv_sec;
    }
    ready = 1;
}

int clock_gettime(clockid_t id, struct timespec *ts) {
    init();
    int r = real_clock_gettime(id, ts);
    if (r == 0 && (id == CLOCK_REALTIME || id == CLOCK_REALTIME_COARSE)) ts->tv_sec += offset_s;
    return r;
}

int gettimeofday(struct timeval *tv, void *tz) {
    struct timespec ts;
    (void)tz;
    clock_gettime(CLOCK_REALTIME, &ts);
    if (tv) {
        tv->tv_sec = ts.tv_sec;
        tv->tv_usec = ts.tv_nsec / 1000;
    }
    return 0;
}

time_t time(time_t *out) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    if (out) *out = ts.tv_sec;
    return ts.tv_sec;
}
