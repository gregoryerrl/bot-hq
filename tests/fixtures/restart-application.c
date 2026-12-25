/* Disposable application used only by the Unix supervisor tests. */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <sys/stat.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

static volatile sig_atomic_t stopped;
static void on_stop(int sig) { (void)sig; stopped = 1; }

/* Replace the receipt atomically, as the application does. */
static int receipt(const char *ready, const char *image, const char *tail) {
    char temp[4200];
    int n = snprintf(temp, sizeof(temp), "%s.partial", ready);
    if (n < 0 || (size_t)n >= sizeof(temp)) return 96;
    FILE *out = fopen(temp, "w");
    if (!out) return 97;
    fprintf(out, "{\"pid\":%d,\"image\":\"%s\"%s}\n", (int)getpid(), image, tail);
    if (fclose(out) || rename(temp, ready)) return 98;
    return 0;
}

int main(int argc, char **argv) {
    const char *data = getenv("BOT_HQ_DATA_DIR");
    const char *ready = getenv("BOT_HQ_RESTART_READY");
    if (!data || !getenv("BOT_HQ_RESTART_ID") || !ready || argc < 1) return 92;
    char path[4096];
    int n = snprintf(path, sizeof(path), "%s/launches", data);
    if (n < 0 || (size_t)n >= sizeof(path)) return 93;
    FILE *out = fopen(path, "a");
    if (!out) return 94;
    fprintf(out, "%s\n", BUILD_NAME);
    if (fclose(out)) return 95;
    /* What the launch passed on the command line, a tab before each. */
    n = snprintf(path, sizeof(path), "%s/arguments", data);
    if (n < 0 || (size_t)n >= sizeof(path)) return 93;
    out = fopen(path, "a");
    if (!out) return 94;
    fprintf(out, "%s", BUILD_NAME);
    for (int i = 1; i < argc; i++) fprintf(out, "\t%s", argv[i]);
    fprintf(out, "\n");
    if (fclose(out)) return 95;
    n = snprintf(path, sizeof(path), "%s/pids", data);
    if (n < 0 || (size_t)n >= sizeof(path)) return 93;
    out = fopen(path, "a");
    if (!out) return 94;
    fprintf(out, "%s %d\n", BUILD_NAME, (int)getpid());
    if (fclose(out)) return 95;
    n = snprintf(path, sizeof(path), "%s/patience", data);
    if (n < 0 || (size_t)n >= sizeof(path)) return 93;
    out = fopen(path, "a");
    if (!out) return 94;
    const char *patience = getenv("BOT_HQ_RESTART_PATIENCE_SECS");
    fprintf(out, "%s %s\n", BUILD_NAME, patience ? patience : "-");
    if (fclose(out)) return 95;
    /* Whether the launch handed this start the data home's lock. */
    n = snprintf(path, sizeof(path), "%s/instance", data);
    if (n < 0 || (size_t)n >= sizeof(path)) return 93;
    out = fopen(path, "a");
    if (!out) return 94;
    const char *instance = getenv("BOT_HQ_INSTANCE_LOCK");
    char lock[4200];
    n = snprintf(lock, sizeof(lock), "%s/.local/instance.lock", data);
    if (n < 0 || (size_t)n >= sizeof(lock)) return 93;
    struct stat named, three;
    int handed = stat(lock, &named) == 0 && fstat(3, &three) == 0
        && named.st_dev == three.st_dev && named.st_ino == three.st_ino;
    fprintf(out, "%s %s %d\n", BUILD_NAME, instance ? instance : "-", handed);
    if (fclose(out)) return 95;
    const char *protocol = getenv("BOT_HQ_RESTART_PROTOCOL");
    if (protocol) {
        n = snprintf(path, sizeof(path), "%s/protocol", data);
        if (n < 0 || (size_t)n >= sizeof(path)) return 93;
        out = fopen(path, "a");
        if (!out) return 94;
        fprintf(out, "%s %s\n", BUILD_NAME, protocol);
        if (fclose(out)) return 95;
    }
    /* Upgrade the databases as the application's opens would: the test
       prepared the upgraded files beside them. */
    if (getenv(MIGRATE_KEY)) {
        const char *files[] = {".local/bot-hq.db", ".local/native/native.db"};
        for (int i = 0; i < 2; i++) {
            char next[4200];
            n = snprintf(path, sizeof(path), "%s/%s", data, files[i]);
            if (n < 0 || (size_t)n >= sizeof(path)) return 93;
            n = snprintf(next, sizeof(next), "%s.next", path);
            if (n < 0 || (size_t)n >= sizeof(next)) return 93;
            if (rename(next, path) && errno != ENOENT) return 102;
        }
    }
    if (getenv(FAIL_KEY)) return 7;
    int r;
    /* Never ready; the admission point is reached only as it is stopped,
       after the supervisor's last read inside the window. */
    if (getenv(LATE_ADMIT_KEY)) {
        /* SIGTERM stays blocked except inside sigsuspend, so it cannot land
           between the check and the wait. */
        sigset_t term, waiting;
        sigemptyset(&term);
        sigaddset(&term, SIGTERM);
        sigprocmask(SIG_BLOCK, &term, &waiting);
        sigdelset(&waiting, SIGTERM);
        signal(SIGTERM, on_stop);
        while (!stopped) sigsuspend(&waiting);
        if ((r = receipt(ready, argv[0], ",\"state\":\"admitting\""))) return r;
        return 7;
    }
    /* The admission point is reached, then the start fails. */
    if (getenv(ADMIT_KEY)) {
        if ((r = receipt(ready, argv[0], ",\"state\":\"admitting\""))) return r;
        return 7;
    }
    /* Signaling serves, the planner reports it cannot open. */
    if (getenv(DEGRADE_KEY)) {
        if ((r = receipt(ready, argv[0], ",\"state\":\"degraded\",\"why\":\"fixture planner unavailable\"")))
            return r;
        sleep(9);
        return 0;
    }
    /* Signaling serves; the planner opens after the window, or never. */
    if (getenv(LATE_KEY) || getenv(SERVE_KEY)) {
        if ((r = receipt(ready, argv[0], ",\"state\":\"serving\""))) return r;
        sleep(6);
        if (getenv(LATE_KEY) && (r = receipt(ready, argv[0], ",\"state\":\"ready\""))) return r;
        sleep(3);
        return 0;
    }
    /* A hung start: alive through the window, never serving. */
    if (!getenv(HANG_KEY) && (r = receipt(ready, argv[0], ""))) return r;
    /* A rebuild replaces the installed file while this start serves. */
    if (getenv(REPLACE_KEY)) {
        char temp[4200];
        n = snprintf(temp, sizeof(temp), "%s.rebuilt", argv[0]);
        if (n < 0 || (size_t)n >= sizeof(temp)) return 99;
        out = fopen(temp, "w");
        if (!out) return 100;
        fprintf(out, "rebuilt\n");
        if (fclose(out) || rename(temp, argv[0])) return 101;
    }
    sleep(7);
    return 0;
}
