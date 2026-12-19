/* Private CB receipt probe. No desktop, bus, network or modem access.
 * Record only the outcome class in a pre-existing, single-link test file. */
#define _GNU_SOURCE
#include <fcntl.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv) {
    char path[PATH_MAX];
    const char prefix[] = "/tmp/a22x-v5-bus-";
    const char suffix[] = "/run/cb-test-only";
    ssize_t n = readlink("/proc/self/exe", path, sizeof path);
    if (argc != 4 || n <= 0 || (size_t)n >= sizeof path ||
        strcmp(argv[0], "a22x-notify") || strcmp(argv[1], "cell-broadcast") ||
        (strcmp(argv[2], "Екстрене сповіщення (тест)") &&
         strcmp(argv[2], "Екстрене сповіщення")) ||
        getenv("DBUS_SESSION_BUS_ADDRESS") || getenv("DBUS_SYSTEM_BUS_ADDRESS"))
        return 2;
    path[n] = 0;
    if (strncmp(path, prefix, sizeof prefix - 1)) return 3;
    char *tail = strchr(path + sizeof prefix - 1, '/');
    if (!tail || strcmp(tail, suffix)) return 4;
    strcpy(tail, "/run/cb.events");
    int fd = open(path, O_APPEND | O_WRONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
    struct stat s;
    if (fd < 0 || fstat(fd, &s) || !S_ISREG(s.st_mode) || s.st_uid != geteuid() ||
        s.st_nlink != 1 || (s.st_mode & 07777) != 0600) return 5;
    char marker = !strcmp(argv[3], "hold") ? 'H' :
        (!strcmp(argv[3], "unknown") ? 'U' : 'C');
    if (write(fd, &marker, 1) != 1 || close(fd)) return 6;
    if (marker == 'H') sleep(25);
    return marker == 'U';
}
