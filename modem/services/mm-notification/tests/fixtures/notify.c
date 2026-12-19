/* Private substitute for a22x-notify. Only append one byte per invocation. */
#include <stdio.h>
#include <string.h>

int main(int argc, char **argv)
{
    FILE *f = fopen(CALLS, "a");
    if (!f)
        return 2;
    int valid = argc == 4 && !strcmp(argv[0], "a22x-notify") &&
        !strcmp(argv[1], "cell-broadcast") &&
        !strcmp(argv[2], "Екстрене сповіщення (тест)") &&
        !strcmp(argv[3], "CB synthetic private");
    fputc(valid ? 'C' : 'U', f);
    fclose(f);
    return !valid;
}
