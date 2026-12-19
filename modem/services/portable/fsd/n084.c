// SPDX-License-Identifier: GPL-2.0-or-later
/* A22x volume-bound compatibility layer for the synthetic file worker.
 * No modem endpoints, device discovery or writes to an original volume.
 */
#include <stdint.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <unistd.h>
#include "upstream/fsd.h"

enum { MOVE = 0x100c, DETAIL = 0x1025, COPY = 1, XYZ = 7u << 23 };
enum { PRIVATE_FILE_MAX = 2u << 20 };

int a22x_worker_main(int argc, char **argv);
int a22x_source_map(struct fsd *, int, uint32_t *);
void fsd_dispatch_base(struct fsd *, unsigned int, uint32_t,
                       const struct fsd_args *, struct fsd_out *);

int main(int argc, char **argv)
{
    if (argc != 4 || strcmp(argv[2], "--source-volume"))
        return 64;
    return a22x_worker_main(argc, argv);
}

int a22x_sources(struct fsd *fsd, int ro, uint32_t *mask)
{
    if (a22x_source_map(fsd, ro, mask) || *mask != XYZ || !fsd->refuse_protect)
        return -1;
    /* The generic worker maps S to nvcfg. n084 uses a different namespace.
     * Leave all non-profile drives absent in both layers.
     */
    for (struct fsd_drive *d = fsd->drives; d->letter; d++)
        if (!strchr("XYZ", d->letter))
            d->writable = 0;
    return 0;
}

static int path(struct fsd *fsd, const struct fsd_arg *arg, struct fsd_path *p)
{
    /* Match only a terminated, printable, bounded, absolute drive path.
     * sb_parse_path enforces the sandbox and rejects reserved names.
     */
    const uint8_t *s = arg->data;
    if (arg->len < 10 || arg->len > 256 || (arg->len & 1) ||
        s[arg->len - 1] || s[arg->len - 2] || s[2] != ':' || s[4] != '\\')
        return FS_BAD_NAME;
    for (size_t i = 0; i + 2 < arg->len; i += 2)
        if (s[i + 1] || s[i] < 32 || s[i] > 126 || s[i] == '/')
            return FS_BAD_NAME;
    if (s[arg->len - 4] == '\\' || !strchr("XYZST", s[0]) ||
        sb_parse_path(fsd, arg, p) || !p->rel[0])
        return FS_BAD_NAME;
    return FS_OK;
}

static int same_contents(int original, int copy, off_t size)
{
    uint8_t a[4096], b[4096];
    struct stat st;
    if (fstat(copy, &st) || st.st_size != size || st.st_nlink != 1 ||
        !S_ISREG(st.st_mode) || (st.st_mode & 0077) || st.st_uid != geteuid())
        return 0;
    for (off_t pos = 0; pos < size; ) {
        size_t n = (size_t)(size - pos);
        if (n > sizeof(a))
            n = sizeof(a);
        if (pread(original, a, n, pos) != (ssize_t)n ||
            pread(copy, b, n, pos) != (ssize_t)n || memcmp(a, b, n))
            return 0;
        pos += (off_t)n;
    }
    return 1;
}

static int mirror(struct fsd *fsd, const struct fsd_path *src, const struct fsd_path *dst)
{
    struct fsd_lookup from, to;
    struct statvfs a, b;
    struct stat st;
    int r;

    /* Only the qualified X -> Y copy syntax. Never expose a general write
     * capability on either drive. No source deletion and no other target.
     */
    if (!fsd->refuse_protect || !src->drv->protect || !dst->drv->protect ||
        src->drv->letter != 'X' || dst->drv->letter != 'Y' || strcmp(src->rel, dst->rel))
        return FS_WRITE_PROT;
    if (fstatvfs(src->drv->ro_fd, &a) || !(a.f_flag & ST_RDONLY) ||
        fstatvfs(dst->drv->ro_fd, &a) || !(a.f_flag & ST_RDONLY) ||
        fstatvfs(dst->drv->rw_fd, &b) || (b.f_flag & ST_RDONLY))
        return FS_WRITE_PROT;
    for (unsigned int i = 0; i < FSD_HANDLES; i++)
        if (fsd->h[i].used && fsd->h[i].drv == dst->drv && !strcmp(fsd->h[i].rel, dst->rel))
            return FS_DENIED;
    r = sb_lookup(fsd, src, &from);
    if (r || from.layer == LAYER_NONE)
        return FS_NOT_FOUND;
    if (from.layer != LAYER_RO || from.is_dir || from.whiteout)
        return FS_DENIED;
    r = sb_lookup(fsd, dst, &to);
    if ((r && r != FS_PATH_NOT_FOUND) || (!r && (to.is_dir || to.whiteout)))
        return FS_DENIED;

    int input = sb_open_file(fsd, src, LAYER_RO, 0, 0, 0);
    if (input < 0)
        return FS_DENIED;
    int result = FS_GENERAL;
    if (!fstat(input, &st) && S_ISREG(st.st_mode) && st.st_nlink == 1 &&
        st.st_size >= 0 && st.st_size <= PRIVATE_FILE_MAX) {
        /* Copy through the worker's bounded temporary file, fsync and rename
         * path. sb_copy_up can address only dst->rw_fd, never dst->ro_fd.
         */
        r = sb_copy_up(fsd, dst, input);
        if (!r) {
            int readback = sb_open_file(fsd, dst, LAYER_RW, 0, 0, 0);
            if (readback >= 0) {
                if (same_contents(input, readback, st.st_size))
                    result = FS_OK;
                close(readback);
            }
        }
    }
    close(input);
    return result;
}

void a22x_dispatch(struct fsd *fsd, unsigned int slot, uint32_t op,
                   const struct fsd_args *args, struct fsd_out *out)
{
    struct fsd_path src, dst;
    if (op == MOVE) {
        if (args->n != 3 || args->a[2].len != 4 || get_le32(args->a[2].data) != COPY ||
            path(fsd, &args->a[0], &src) || path(fsd, &args->a[1], &dst)) {
            fsd_out_u32(out, (uint32_t)FS_PARAM);
            return;
        }
        if (src.drv->letter != 'Z' || dst.drv->letter != 'Z') {
            fsd_out_u32(out, (uint32_t)mirror(fsd, &src, &dst));
            return;
        }
    }
    if (op == DETAIL && args->n == 1 && !path(fsd, &args->a[0], &src) &&
        (src.drv->letter == 'T' || (src.drv->letter == 'S' && !strncmp(src.rel, "mdota/", 6))) &&
        src.drv->ro_fd < 0 && src.drv->rw_fd < 0) {
        /* n084's response to a genuinely absent OTA resource. */
        const uint8_t detail[24] = {0};
        fsd_out_u32(out, (uint32_t)FS_NOT_FOUND);
        fsd_out_add(out, detail, sizeof(detail));
        return;
    }
    fsd_dispatch_base(fsd, slot, op, args, out);
}
