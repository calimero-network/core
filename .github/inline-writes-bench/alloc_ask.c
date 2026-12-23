// Loaded into every side: for each path that appears in $HEAP_ASK, what the allocator holds.
// `trim PATH` also gives glibc's free pages back. The program itself is not changed.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <malloc.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef int (*ctl_fn)(const char *, void *, size_t *, void *, size_t);

static size_t total(ctl_fn ctl, const char *name) {
    size_t value = 0, len = sizeof(value);
    ctl(name, &value, &len, NULL, 0);
    return value;
}

static void answer(const char *to, int trim) {
    char tmp[600], arenas[600];
    snprintf(tmp, sizeof(tmp), "%s.tmp", to);
    ctl_fn ctl = (ctl_fn)dlsym(RTLD_DEFAULT, "mallctl");
    FILE *f = fopen(tmp, "w");
    if (!f) return;
    if (ctl) {
        uint64_t epoch = 1;
        size_t len = sizeof(epoch);
        ctl("epoch", &epoch, &len, &epoch, len);
        fprintf(f, "{\"allocator\":\"jemalloc\",\"live\":%zu,\"active\":%zu,\"resident\":%zu,\"arenas\":%u}",
                total(ctl, "stats.allocated"), total(ctl, "stats.active"), total(ctl, "stats.resident"),
                (unsigned)total(ctl, "opt.narenas"));
    } else {
        if (trim) malloc_trim(0);
        struct mallinfo2 m = mallinfo2();
        fprintf(f, "{\"allocator\":\"glibc\",\"live\":%zu,\"free\":%zu,\"mapped\":%zu}", m.uordblks + m.hblkhd,
                m.fordblks, m.hblkhd);
        snprintf(arenas, sizeof(arenas), "%s.arenas", to);
        FILE *x = fopen(arenas, "w");
        if (x) malloc_info(0, x), fclose(x);
    }
    fclose(f);
    rename(tmp, to);
}

static void *serve(void *arg) {
    const char *ask = arg;
    for (;; usleep(200000)) {
        if (access(ask, F_OK)) continue;  // no allocation while nobody asks
        char line[512] = {0};
        FILE *f = fopen(ask, "r");
        if (!f) continue;
        size_t n = fread(line, 1, sizeof(line) - 1, f);
        fclose(f);
        if (!n) continue;
        unlink(ask);
        int trim = !strncmp(line, "trim ", 5);
        answer(line + (trim ? 5 : 0), trim);
    }
    return NULL;
}

__attribute__((constructor)) static void start(void) {
    const char *ask = getenv("HEAP_ASK");
    pthread_t t;
    if (ask && !pthread_create(&t, NULL, serve, strdup(ask))) pthread_detach(t);
}
