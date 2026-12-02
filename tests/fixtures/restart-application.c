/* Disposable application used only by the Unix supervisor tests. */
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(void) {
    const char *data = getenv("BOT_HQ_DATA_DIR");
    if (!data || !getenv("BOT_HQ_RESTART_ID")) return 92;
    char path[4096];
    int n = snprintf(path, sizeof(path), "%s/launches", data);
    if (n < 0 || (size_t)n >= sizeof(path)) return 93;
    FILE *out = fopen(path, "a");
    if (!out) return 94;
    fprintf(out, "%s\n", BUILD_NAME);
    if (fclose(out)) return 95;
    if (getenv(FAIL_KEY)) return 7;
    sleep(7);
    return 0;
}
