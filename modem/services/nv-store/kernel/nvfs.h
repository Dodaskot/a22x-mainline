/* SPDX-License-Identifier: GPL-2.0-only */
/* The modem's file service, for every request from the first one.
 * Files come from one image which user space reads from the phone's own
 * partitions (a22x-nv). Nothing of a particular phone is compiled in.
 * The same source builds in the kernel module and in the host test. */
#ifndef A22X_NVFS_H
#define A22X_NVFS_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdint.h>
#include <stddef.h>
typedef uint8_t u8; typedef uint16_t u16; typedef uint32_t u32; typedef int32_t s32; typedef uint64_t u64;
#endif

#define NVFS_FILES 1024U
#define NVFS_DIRS 64U
#define NVFS_HANDLES 128U
#define NVFS_PATH 160U
#define NVFS_FILE_MAX (2U << 20)
#define NVFS_TOTAL_MAX (64U << 20)
#define NVFS_FRAME 20000U
#define NVFS_IO_MAX 16384U

/* Why a request was not answered. Nothing is sent then. */
enum { NVFS_UNSUPPORTED = 1, NVFS_MALFORMED = 2, NVFS_FULL = 3 };

struct nvfs_file { char path[NVFS_PATH]; u8 *data; u32 size, capacity; u8 used, changed, created; };
struct nvfs_handle { s32 file; u32 offset, flags; };
struct nvfs {
	struct nvfs_file files[NVFS_FILES];
	char dirs[NVFS_DIRS][NVFS_PATH];
	struct nvfs_handle handles[NVFS_HANDLES];
	u32 file_count, dir_count, bytes, blocks;
	/* Counters for the journal. No names, no content. */
	u32 requests, missing, created, deleted, writes, unsupported, last_op, last_reason;
	char last_name[NVFS_PATH];
	/* A WRITE which the modem sends in several frames. */
	u8 *assembly; u32 assembly_size, assembly_parts;
	void *(*alloc)(size_t); void (*free)(void *);
};

int nvfs_init(struct nvfs *fs, void *(*alloc)(size_t), void (*release)(void *));
void nvfs_destroy(struct nvfs *fs);
/* Load the whole store from an image "A22XNVS1". 0 or a negative reason. */
int nvfs_load(struct nvfs *fs, const u8 *image, size_t n);
/* Size of an image of the present files, and the image itself. */
size_t nvfs_image_size(const struct nvfs *fs);
int nvfs_image(const struct nvfs *fs, u8 *out, size_t cap);
/* One frame from the modem. Returns 1 and a reply, 0 if the frame was one
 * part of a longer request and needs no reply, or a negative NVFS_ reason.
 * `first8` is the value of the reply's sequence word. */
int nvfs_request(struct nvfs *fs, const u8 *q, size_t n, u32 first8, u8 *out, size_t cap, size_t *outn);
#endif
