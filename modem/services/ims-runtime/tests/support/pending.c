/* Isolated lifecycle fixture only. It never submits or reads any commands.
 * SIM1 keeps stdin open. SIM2 closes it before "ready" for a real EPIPE.
 * The test owner drives both deadlines and reaps this child through Client.
 */
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 11 || strcmp(argv[1],"--slot") ||
        (strcmp(argv[2],"1") && strcmp(argv[2],"2")) ||
        strcmp(argv[3],"--generation") || strcmp(argv[4],"7") ||
        strcmp(argv[5],"--events-fd") || strcmp(argv[7],"--actions-fd") ||
        strcmp(argv[9],"--marker-dir")) return 2;
    if (signal(SIGTERM, SIG_IGN)==SIG_ERR) return 3;
    if (argv[2][0]=='2' && close(STDIN_FILENO)) return 4;
    int fd=atoi(argv[8]);
    if (fd<3 || dprintf(fd,"%s 7 ready 1\n",argv[2])<0) return 5;
    for (;;) pause();
}
