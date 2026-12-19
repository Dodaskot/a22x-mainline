/* Standalone synthetic child. No buses, desktop, files or system commands.
 * Its only output is a single outcome marker to the unlinked test sink. */
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

extern char **environ;

int main(int argc, char **argv)
{
    struct stat input, output, error;
    if (argc != 4 || strcmp(argv[0], "a22x-notify") ||
        strcmp(argv[1], "cell-broadcast") ||
        strcmp(argv[2], "Екстрене сповіщення (тест)") ||
        !environ[0] || strcmp(environ[0], "PATH=/usr/bin:/bin") || environ[1] ||
        fstat(0, &input) || fstat(1, &output) || fstat(2, &error) ||
        !S_ISREG(input.st_mode) || input.st_nlink != 0 ||
        input.st_ino != output.st_ino || input.st_ino != error.st_ino)
        return 91;

    for (int fd = 3; fd < 256; fd++) {
        if (fcntl(fd, F_GETFD) != -1 || errno != EBADF)
            return 95;
    }

    if (!strcmp(argv[3], "hang")) {
        if (write(2, "h", 1) != 1)
            return 92;
        for (;;)
            pause();
    }
    if (!strcmp(argv[3], "unknown")) {
        if (write(2, "u", 1) != 1)
            return 93;
        return 1;
    }
    if (strcmp(argv[3], "ok") && strcmp(argv[3], "Вітаю � «x»\n'$()*"))
        return 94;
    return write(1, "c", 1) != 1;
}
