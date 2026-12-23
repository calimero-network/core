// Loaded beside jemalloc: a dump of the heap, and jemalloc's own totals, for each file that
// appears as $HEAP_ASK. The program itself is not changed.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int mallctl(const char *, void *, size_t *, void *, size_t);

static size_t total(const char *name) {
    size_t value = 0, len = sizeof(value);
    mallctl(name, &value, &len, NULL, 0);
    return value;
}

static void *serve(void *arg) {
    const char *ask = arg;
    for (;; usleep(100000)) {
        char to[512] = {0}, path[600];
        FILE *f = fopen(ask, "r");
        if (!f) continue;
        size_t n = fread(to, 1, sizeof(to) - 1, f);
        fclose(f);
        if (!n) continue;
        uint64_t epoch = 1;
        size_t len = sizeof(epoch);
        mallctl("epoch", &epoch, &len, &epoch, len);
        snprintf(path, sizeof(path), "%s.heap", to);
        const char *name = path;
        int dumped = mallctl("prof.dump", NULL, NULL, &name, sizeof(name));
        snprintf(path, sizeof(path), "%s.totals.tmp", to);
        if ((f = fopen(path, "w"))) {
            fprintf(f, "{\"allocated\":%zu,\"active\":%zu,\"resident\":%zu,\"mapped\":%zu,\"dumped\":%s}",
                    total("stats.allocated"), total("stats.active"), total("stats.resident"), total("stats.mapped"),
                    dumped ? "false" : "true");
            fclose(f);
        }
        unlink(ask);
        char done[600];
        snprintf(done, sizeof(done), "%s.totals", to);
        rename(path, done);
    }
    return NULL;
}

__attribute__((constructor)) static void start(void) {
    const char *ask = getenv("HEAP_ASK");
    pthread_t t;
    if (ask && !pthread_create(&t, NULL, serve, strdup(ask))) pthread_detach(t);
}
