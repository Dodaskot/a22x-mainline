#ifndef A22X_MM_CORE_H
#define A22X_MM_CORE_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

#define A22X_MM_ABI_V1 0x00010000u
#define A22X_MM_MAX_BYTES 32768u
#define A22X_MM_MAX_ROWS 64u
#define A22X_MM_CALLS 1u
#define A22X_MM_STRICT 2u
#define A22X_MM_INVALID (-1)
#define A22X_MM_LIMIT (-2)
#define A22X_MM_BOUNDARY (-3)
#define A22X_MM_CAPACITY (-4)

struct a22x_mm_row_v1 {
    uint32_t sequence;
    uint32_t millis;
    uint32_t start;
    uint32_t size;
};

uint32_t a22x_mm_abi_v1(void);
/* Nonoverlapping caller buffers for the duration of this call only.
 * Null pointers require zero extent. Returns a row count on success, or
 * a negative error without changing the output. Bytes exclude the LF. */
int32_t a22x_mm_events_v1(const uint8_t *input, size_t len, uint32_t seen, uint32_t flags,
                          struct a22x_mm_row_v1 *out, size_t capacity);
#ifdef __cplusplus
}
#endif
#endif
