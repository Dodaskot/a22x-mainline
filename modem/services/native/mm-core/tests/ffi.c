/* CPU lower bound for calling the same exported C functions from C. */
#define _POSIX_C_SOURCE 200809L
#include "a22x_mm_core.h"
#include <assert.h>
#include <stdio.h>
#include <time.h>

static uint64_t now_ns(void) {
    struct timespec now;
    assert(clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &now) == 0);
    return (uint64_t)now.tv_sec * 1000000000U + (uint64_t)now.tv_nsec;
}

int main(void) {
    struct a22x_mm_row_v1 rows[A22X_MM_MAX_ROWS];
    static const uint8_t bytes[] = "1 1 010203\n";
    const unsigned samples = 1000000;
    uint64_t start = now_ns();
    for (unsigned i = 0; i < samples; i++) {
        assert(a22x_mm_abi_v1() == A22X_MM_ABI_V1);
    }
    uint64_t between = now_ns();
    for (unsigned i = 0; i < samples; i++) {
        assert(a22x_mm_events_v1(bytes, 0, 0, 0, rows, A22X_MM_MAX_ROWS) == 0);
    }
    uint64_t third = now_ns();
    for (unsigned i = 0; i < samples; i++) {
        assert(a22x_mm_events_v1(bytes, sizeof(bytes)-1, 0, A22X_MM_CALLS, rows, A22X_MM_MAX_ROWS) == 1);
    }
    uint64_t end = now_ns();
    printf("{\"abi\":%.3f,\"empty\":%.3f,\"one\":%.3f}\n",
           (between-start)/(double)samples, (third-between)/(double)samples, (end-third)/(double)samples);
    return 0;
}
