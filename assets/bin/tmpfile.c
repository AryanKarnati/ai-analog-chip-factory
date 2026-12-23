/* ngspice calls tmpfile(), which always uses /tmp. This one uses $TMPDIR, else the current folder. See ./ngspice. */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

FILE *tmpfile(void) {
    char path[4096];
    const char *dir = getenv("TMPDIR");
    int n = snprintf(path, sizeof path, "%s/ngspice-XXXXXX", dir && *dir ? dir : ".");
    if (n < 0 || n >= (int)sizeof path) return NULL;
    int fd = mkstemp(path);
    if (fd < 0) return NULL;
    unlink(path);
    return fdopen(fd, "w+b");
}

FILE *tmpfile64(void) { return tmpfile(); }
