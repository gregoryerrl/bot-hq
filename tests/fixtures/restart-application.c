/* Disposable application used only by the Unix supervisor tests. */
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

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
    n = snprintf(path, sizeof(path), "%s/pids", data);
    if (n < 0 || (size_t)n >= sizeof(path)) return 93;
    out = fopen(path, "a");
    if (!out) return 94;
    fprintf(out, "%s %d\n", BUILD_NAME, (int)getpid());
    if (fclose(out)) return 95;
    if (getenv(FAIL_KEY)) return 7;
    /* A hung start: alive through the window, never serving. */
    if (!getenv(HANG_KEY)) {
        char temp[4200];
        n = snprintf(temp, sizeof(temp), "%s.partial", ready);
        if (n < 0 || (size_t)n >= sizeof(temp)) return 96;
        out = fopen(temp, "w");
        if (!out) return 97;
        fprintf(out, "{\"pid\":%d,\"image\":\"%s\"}\n", (int)getpid(), argv[0]);
        if (fclose(out) || rename(temp, ready)) return 98;
    }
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
