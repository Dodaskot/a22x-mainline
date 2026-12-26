/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCB_ACCESS_H
#define A22X_CCB_ACCESS_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stddef.h>
#include <stdint.h>
typedef uint32_t u32;
#endif

#define A22X_CCB_ABI 0x41434301U
#define A22X_CCB_SP16_ABI 0x41434302U
/* ABI4 adds only a fixed 68-byte UL page readback. */
#define A22X_CCB_NR_ABI 0x41434304U
enum a22x_ccb_op {
 ACCB_QUERY=0, ACCB_CHECK=1, ACCB_READ32=2, ACCB_WRITE32=3,
 ACCB_COPY_FROM=4, ACCB_COPY_TO=5, ACCB_BARRIER=6,
 ACCB_SP16_QUERY=16, ACCB_SP16_CHECK=17, ACCB_SP16_BARRIER=18,
 ACCB_NR_QUERY=32, ACCB_NR_CHECK=33, ACCB_NR_BARRIER=34
};
enum a22x_ccb_area { ACCB_DL=1, ACCB_UL=2, ACCB_SP16_DL=3, ACCB_SP16_UL=4,
 ACCB_NR_DL=5, ACCB_NR_UL=6, ACCB_NR_RAW=7 };

/* Admission is separate for the old logical1 peer and SP control row0. */
static inline int accb_is_sp16(u32 op,u32 area)
{ return op==ACCB_SP16_QUERY || op==ACCB_SP16_CHECK ||
         op==ACCB_SP16_BARRIER || area==ACCB_SP16_DL || area==ACCB_SP16_UL; }
static inline int accb_is_nr(u32 op,u32 area)
{ return op==ACCB_NR_QUERY || op==ACCB_NR_CHECK || op==ACCB_NR_BARRIER ||
         area==ACCB_NR_DL || area==ACCB_NR_UL || area==ACCB_NR_RAW; }
struct a22x_ccb_cap { u32 abi,generation,bank_base,bank_size; };

/* QUERY: generation/area/off=0, buffer points to exactly one cap.
 * Other operations require the currently claimed generation. No pointer to
 * shared memory is returned. Byte offsets are relative to the selected row.
 * CHECK/BARRIER: area/off=0, buffer=NULL, bytes=0.
 * READ32/WRITE32 use a CPU u32; COPY operations use fixed wire bytes.
 * Errors do not authorize retries after a prior successful operation.
 */
int a22x_ccci_cycle_ccb_access(u32 generation,u32 op,u32 area,u32 off,
                             void *buffer,size_t bytes);
int a22x_ccci_prep_ccb_access(u32 op,u32 area,u32 off,void *buffer,size_t bytes);
int a22x_smem_ccb_access(u32 op,u32 area,u32 off,void *buffer,size_t bytes);
#endif
