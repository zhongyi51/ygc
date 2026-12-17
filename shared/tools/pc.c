// Lab instrumentation only, Linux x86-64. A POSIX thread CPU timer for
// each of our own existing threads. Warm the workers first. Never load
// or instrument another program. No allocator or I/O in the signal path.
#define _GNU_SOURCE
#include <assert.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>

#define NTHREAD 24
#define NSAMPLE 65536
_Static_assert(ATOMIC_LONG_LOCK_FREE == 2 && ATOMIC_INT_LOCK_FREE == 2, "need lock-free counters");
struct worker {
    char name[64];
    timer_t timer;
    clockid_t clock;
    uint64_t start_ns;
    uint64_t elapsed_ns;
    _Atomic unsigned count, overrun;
    _Atomic unsigned long addresses[NSAMPLE];
};
static struct worker workers[NTHREAD];
static int worker_count;
static _Atomic int enabled;

static void record(int sig, siginfo_t *si, void *context) {
    if (!atomic_load_explicit(&enabled, memory_order_acquire) ||
        sig != SIGPROF || si->si_code != SI_TIMER) return;
    unsigned index = si->si_value.sival_int;
    if (index >= NTHREAD) return;
    struct worker *w = &workers[index];
    unsigned slot = atomic_fetch_add_explicit(&w->count, 1, memory_order_relaxed);
    atomic_fetch_add_explicit(&w->overrun, si->si_overrun, memory_order_relaxed);
    if (slot < NSAMPLE) {
        ucontext_t *u = context;
        atomic_store_explicit(&w->addresses[slot],
            (unsigned long)u->uc_mcontext.gregs[REG_RIP], memory_order_relaxed);
    }
}

static uint64_t now(clockid_t clock) {
    struct timespec t;
    if (clock_gettime(clock, &t) != 0) {
        perror("thread clock");
        exit(2);
    }
    return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}

void ygc_lab_sample_start(void) {
    struct sigaction a = {.sa_sigaction = record, .sa_flags = SA_RESTART | SA_SIGINFO};
    sigemptyset(&a.sa_mask);
    assert(!sigaction(SIGPROF, &a, NULL));
    DIR *tasks = opendir("/proc/self/task");
    assert(tasks);
    struct dirent *entry;
    while ((entry = readdir(tasks))) {
        int tid = atoi(entry->d_name);
        if (!tid) continue;
        char path[128];
        snprintf(path, sizeof(path), "/proc/self/task/%d/comm", tid);
        FILE *stream = fopen(path, "r");
        if (!stream) continue;
        assert(worker_count < NTHREAD);
        struct worker *w = &workers[worker_count];
        char *line = fgets(w->name, sizeof(w->name), stream);
        fclose(stream);
        if (!line) continue;
        w->name[strcspn(w->name, "\n")] = 0;
        // Linux MAKE_THREAD_CPUCLOCK(tid, CPUCLOCK_SCHED).
        w->clock = (clockid_t)(((~(unsigned)tid) << 3) | 6u);
        struct sigevent ev = {
            .sigev_notify = SIGEV_THREAD_ID,
            .sigev_signo = SIGPROF,
            .sigev_value.sival_int = worker_count,
            ._sigev_un._tid = tid
        };
        if (timer_create(w->clock, &ev, &w->timer)) {
            perror("thread CPU timer");
            exit(2);
        }
        ++worker_count;
    }
    closedir(tasks);
    const char *setting = getenv("YGC_SAMPLE_US");
    long usec = setting ? strtol(setting, NULL, 10) : 5209;
    assert(usec >= 500 && usec < 1000000);
    struct itimerspec interval = {
        .it_value = {0, usec * 1000},
        .it_interval = {0, usec * 1000}
    };
    atomic_store_explicit(&enabled, 1, memory_order_release);
    for (int i = 0; i < worker_count; ++i) {
        struct worker *w = &workers[i];
        w->start_ns = now(w->clock);
        assert(!timer_settime(w->timer, 0, &interval, NULL));
    }
}

void ygc_lab_sample_finish(void) {
    atomic_store_explicit(&enabled, 0, memory_order_release);
    for (int i = 0; i < worker_count; ++i) {
        struct worker *w = &workers[i];
        w->elapsed_ns = now(w->clock) - w->start_ns;
        assert(!timer_delete(w->timer));
    }
    for (int i = 0; i < worker_count; ++i) {
        struct worker *w = &workers[i];
        unsigned n = atomic_load(&w->count);
        assert(n < NSAMPLE);
        printf("THREAD %d %s %lu %u %u\n", i, w->name, (unsigned long)w->elapsed_ns,
               n, atomic_load(&w->overrun));
        for (unsigned s = 0; s < n; ++s) {
            unsigned long pc = atomic_load(&w->addresses[s]);
            Dl_info info;
            if (!pc || !dladdr((void *)pc,&info)) {
                printf("PC %d unknown 0\n",i);
                continue;
            }
            const char *base = strrchr(info.dli_fname, '/');
            printf("PC %d %s %lx\n",i, base ? base+1 : info.dli_fname,
                   pc - (unsigned long)info.dli_fbase);
        }
    }
    fflush(stdout);
}
