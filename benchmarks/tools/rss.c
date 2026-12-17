// A small launcher so Python's pre-exec RSS cannot set the child's peak.
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    pid_t child = fork();
    if (child == -1) {
        perror("fork");
        return 1;
    }
    if (!child) {
        execvp(argv[1], argv + 1);
        perror("execvp");
        _exit(127);
    }
    int status;
    struct rusage usage;
    while (wait4(child, &status, 0, &usage) == -1) {
        if (errno == EINTR) continue;
        perror("wait4");
        return 1;
    }
    if (!WIFEXITED(status)) return 128 + WTERMSIG(status);
    printf("RSS %ld\n", usage.ru_maxrss);
    // Full child including startup, warmups, worker threads and cleanup.
    printf("CPU_US %lld %lld\n",
           (long long)usage.ru_utime.tv_sec * 1000000 + usage.ru_utime.tv_usec,
           (long long)usage.ru_stime.tv_sec * 1000000 + usage.ru_stime.tv_usec);
    return WEXITSTATUS(status);
}
