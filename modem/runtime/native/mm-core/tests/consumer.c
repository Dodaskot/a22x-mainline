/* Independent C consumer. Synthetic binary records through stdin only.
 * Input and output use the native 32-bit little-endian fixture format. */
#include "a22x_mm_core.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
_Static_assert(sizeof(struct a22x_mm_row_v1) == 16, "ABI row size");

int main(void) {
    uint8_t input[A22X_MM_MAX_BYTES];
    struct a22x_mm_row_v1 rows[A22X_MM_MAX_ROWS];
    uint32_t abi = a22x_mm_abi_v1();
    assert(abi == A22X_MM_ABI_V1);
    memset(rows, 0x55, sizeof(rows));
    assert(a22x_mm_events_v1(NULL, 0, 0, 0, NULL, 0) == 0);
    assert(a22x_mm_events_v1(NULL, 1, 0, 0, rows, A22X_MM_MAX_ROWS) == A22X_MM_INVALID);
    assert(a22x_mm_events_v1(input, 0, 0, 4, rows, A22X_MM_MAX_ROWS) == A22X_MM_INVALID);
    assert(a22x_mm_events_v1(input, 0, 0, 0, NULL, 1) == A22X_MM_INVALID);
    assert(a22x_mm_events_v1((const uint8_t *)rows, 3, 0, 1, rows, 1) == A22X_MM_INVALID);
    assert(a22x_mm_events_v1(input, 1, 0, 0, (void *)((uint8_t *)rows + 1), 1) == A22X_MM_INVALID);
    const uint8_t bad[] = "1 1 010203\n2 2 bad\n";
    assert(a22x_mm_events_v1(bad, sizeof(bad)-1, 0, 3, rows, 1) == A22X_MM_BOUNDARY);
    assert(a22x_mm_events_v1(bad, sizeof(bad)-1, 0, 1, NULL, 0) == A22X_MM_CAPACITY);
    assert(rows[0].sequence == 0x55555555u);
    assert(fwrite(&abi, sizeof(abi), 1, stdout) == 1);
    for (;;) {
        uint32_t header[3];
        size_t n = fread(header, 1, sizeof(header), stdin);
        if (!n && feof(stdin)) break;
        assert(n == sizeof(header) && header[0] <= sizeof(input));
        assert(fread(input, 1, header[0], stdin) == header[0]);
        memset(rows, 0x55, sizeof(rows));
        int32_t result = a22x_mm_events_v1(input, header[0], header[1], header[2], rows, A22X_MM_MAX_ROWS);
        assert(result >= A22X_MM_CAPACITY && result <= (int32_t)A22X_MM_MAX_ROWS);
        assert(fwrite(&result, sizeof(result), 1, stdout) == 1);
        if (result > 0) {
            assert(fwrite(rows, sizeof(*rows), (size_t)result, stdout) == (size_t)result);
        }
        size_t end = result > 0 ? (size_t)result : 0;
        for (size_t i = end; i < A22X_MM_MAX_ROWS; ++i) {
            assert(rows[i].sequence == 0x55555555u && rows[i].millis == 0x55555555u);
            assert(rows[i].start == 0x55555555u && rows[i].size == 0x55555555u);
        }
    }
    return ferror(stdin) || ferror(stdout);
}
