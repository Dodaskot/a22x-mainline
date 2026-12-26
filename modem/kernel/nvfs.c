// SPDX-License-Identifier: GPL-2.0-only
#include "nvfs.h"
#ifdef __KERNEL__
#include <linux/string.h>
#else
#include <string.h>
#endif

static u32 rd(const u8 *p) { return (u32)p[0] | (u32)p[1] << 8 | (u32)p[2] << 16 | (u32)p[3] << 24; }
static void wr(u8 *p, u32 v) { p[0] = (u8)v; p[1] = (u8)(v >> 8); p[2] = (u8)(v >> 16); p[3] = (u8)(v >> 24); }
static u32 fnv(const u8 *b, size_t n) { u32 h = 2166136261U; for (size_t i = 0; i < n; i++) h = (h ^ b[i]) * 16777619U; return h; }

/* Operations of the modem's file protocol (vendor fs_gprot.h and the 15 stock traces). */
enum { OP_OPEN = 0x1001, OP_SEEK = 0x1002, OP_READ = 0x1003, OP_WRITE = 0x1004, OP_CLOSE = 0x1005, OP_MKDIR = 0x1007,
       OP_SIZE = 0x1009, OP_COPYFILE = 0x100c, OP_DISKINFO = 0x100e, OP_DELETE = 0x100f, OP_ATTR = 0x1010,
       OP_CONTROL = 0x101c, OP_COMPOUND = 0x1022, OP_DETAIL = 0x1025 };
/* Open flags by bit. */
enum { F_READ_ONLY = 0x100, F_DIR = 0x800, F_CREATE = 0x10000, F_CREATE_ALWAYS = 0x20000, F_KNOWN = 0x21030f00 };
enum { E_NOT_FOUND = -9, E_BAD_HANDLE = -10, E_EXISTS = -18 };
/* Return codes of an error reply (vendor fs_gprot.h): a bad argument, and the general error which the
 * vendor's file server gives for an operation it does not carry out. */
enum { E_PARAM = -2, E_GENERAL = -18 };
enum { ATTR_DIR = 0x10, ATTR_FILE = 0x20 };
#define DIR_HANDLE (-2)

int nvfs_init(struct nvfs *fs, void *(*alloc)(size_t), void (*release)(void *))
{
	if (!fs || !alloc || !release) return -NVFS_MALFORMED;
	memset(fs, 0, sizeof(*fs)); fs->alloc = alloc; fs->free = release;
	for (unsigned i = 0; i < NVFS_HANDLES; i++) fs->handles[i].file = -1;
	return 0;
}
void nvfs_destroy(struct nvfs *fs)
{
	if (!fs || !fs->free) return;
	for (unsigned i = 0; i < NVFS_FILES; i++) if (fs->files[i].data) fs->free(fs->files[i].data);
	if (fs->assembly) fs->free(fs->assembly);
	memset(fs, 0, sizeof(*fs));
}

/* The four drives. T is the read-only part of the system image, which holds no file here. */
static const char *root_of(u8 letter)
{
	switch (letter) {
	case 'X': return "/mnt/vendor/protect_f/md/";
	case 'Y': return "/mnt/vendor/protect_s/md/";
	case 'Z': return "/mnt/vendor/nvdata/md/";
	case 'S': return "/mnt/vendor/nvcfg/";
	case 'T': return "/vendor/etc/";
	default: return NULL;
	}
}
static int writable(const char *p) { return strncmp(p, "/vendor/", 8) != 0; }

/* "Z:\A\B" in 16-bit characters with a final zero. A name which ends in a
 * separator, as "X:\", is the drive itself. */
static int get_path(const u8 *p, u32 n, char out[NVFS_PATH])
{
	const char *root; size_t at;
	if (n < 8 || (n & 1) || n > 2 * NVFS_PATH || p[n - 1] || p[n - 2] || p[1] || p[2] != ':' || p[3] || p[4] != '\\' || p[5]) return -NVFS_MALFORMED;
	root = root_of(p[0]); if (!root) return -NVFS_UNSUPPORTED;
	at = strlen(root); memcpy(out, root, at);
	for (u32 i = 6; i < n - 2; i += 2) {
		u8 c = p[i];
		if (p[i + 1] || c < 33 || c > 126) return -NVFS_MALFORMED;
		if (c == '\\') c = '/';
		if (c == '/' && out[at - 1] == '/') continue;
		if (at + 2 >= NVFS_PATH) return -NVFS_MALFORMED;
		out[at++] = (char)c;
	}
	while (at > 1 && out[at - 1] == '/') at--;
	out[at] = 0;
	for (const char *s = out; *s; s++) if (s[0] == '/' && s[1] == '.' && (s[2] == '/' || !s[2] || (s[2] == '.' && (s[3] == '/' || !s[3])))) return -NVFS_MALFORMED;
	return 0;
}
static int find(const struct nvfs *fs, const char *p)
{
	for (unsigned i = 0; i < NVFS_FILES; i++) if (fs->files[i].used && !strcmp(fs->files[i].path, p)) return (int)i;
	return -1;
}
static int is_dir(const struct nvfs *fs, const char *p)
{
	size_t n = strlen(p);
	for (unsigned d = 0; d < 5; d++) { const char *r = root_of("XYZST"[d]); if (!strncmp(r, p, n) && strlen(r) == n + 1) return 1; }
	for (unsigned i = 0; i < fs->dir_count; i++) if (!strcmp(fs->dirs[i], p)) return 1;
	for (unsigned i = 0; i < NVFS_FILES; i++) if (fs->files[i].used && !strncmp(fs->files[i].path, p, n) && fs->files[i].path[n] == '/') return 1;
	return 0;
}
static int add_dir(struct nvfs *fs, const char *p)
{
	if (is_dir(fs, p)) return 0;
	if (fs->dir_count >= NVFS_DIRS || strlen(p) >= NVFS_PATH) return -NVFS_FULL;
	strcpy(fs->dirs[fs->dir_count++], p); return 0;
}
static int reserve(struct nvfs *fs, struct nvfs_file *f, u32 need)
{
	u32 cap; u8 *data;
	if (need <= f->capacity) return 0;
	if (need > NVFS_FILE_MAX) return -NVFS_FULL;
	cap = f->capacity ? f->capacity : 1024; while (cap < need) cap *= 2;
	if (cap > NVFS_FILE_MAX) cap = NVFS_FILE_MAX;
	if (fs->bytes - f->capacity + cap > NVFS_TOTAL_MAX) return -NVFS_FULL;
	data = fs->alloc(cap); if (!data) return -NVFS_FULL;
	memset(data, 0, cap); if (f->size) memcpy(data, f->data, f->size);
	if (f->data) fs->free(f->data);
	fs->bytes += cap - f->capacity; f->data = data; f->capacity = cap; return 0;
}
static int create(struct nvfs *fs, const char *p)
{
	for (unsigned i = 0; i < NVFS_FILES; i++) if (!fs->files[i].used && !fs->files[i].data) {
		struct nvfs_file *f = &fs->files[i];
		if (strlen(p) >= NVFS_PATH) return -1;
		memset(f, 0, sizeof(*f)); strcpy(f->path, p); f->used = 1; fs->file_count++; return (int)i;
	}
	return -1;
}
static void drop(struct nvfs *fs, int i)
{
	struct nvfs_file *f = &fs->files[i];
	if (f->data) { fs->bytes -= f->capacity; fs->free(f->data); }
	memset(f, 0, sizeof(*f)); fs->file_count--;
}

/* Version 1: the 24-byte head, then the entries. Version 2: one more word after the
 * head, the size of drive Z: (the settings partition, as statfs gives it on the
 * phone) in units of 4096 bytes, which DISKINFO reports; then the entries. With
 * version 1 the size is not known and DISKINFO gets an error reply. */
int nvfs_load(struct nvfs *fs, const u8 *image, size_t n)
{
	size_t at = 24; u32 count, version;
	if (!fs || !image || n < 24 || memcmp(image, "A22XNVS1", 8) || rd(image + 16) != n || rd(image + 20) != fnv(image + 24, n - 24)) return -NVFS_MALFORMED;
	version = rd(image + 8);
	if (version == 2) { if (n < 28 || !rd(image + 24)) return -NVFS_MALFORMED; fs->blocks = rd(image + 24); at = 28; }
	else if (version != 1) return -NVFS_MALFORMED;
	count = rd(image + 12); if (count > NVFS_FILES) return -NVFS_FULL;
	for (u32 k = 0; k < count; k++) {
		u32 pn, size; size_t data; int i; char path[NVFS_PATH];
		if (n - at < 8) return -NVFS_MALFORMED;
		pn = rd(image + at); size = rd(image + at + 4); at += 8;
		if (!pn || pn >= NVFS_PATH || pn > n - at) return -NVFS_MALFORMED;
		memcpy(path, image + at, pn); path[pn] = 0; data = at + ((pn + 3) & ~3U);
		if (data > n || size > NVFS_FILE_MAX || size > n - data || strlen(path) != pn || path[0] != '/' || find(fs, path) >= 0) return -NVFS_MALFORMED;
		/* A name with a final separator is a directory which may be empty. */
		if (path[pn - 1] == '/') { path[pn - 1] = 0; if (size || add_dir(fs, path)) return -NVFS_MALFORMED; at = data; continue; }
		i = create(fs, path); if (i < 0 || reserve(fs, &fs->files[i], size ? size : 1)) return -NVFS_FULL;
		memcpy(fs->files[i].data, image + data, size); fs->files[i].size = size;
		at = data + ((size + 3) & ~3U); if (at > n) return -NVFS_MALFORMED;
	}
	return at == n ? 0 : -NVFS_MALFORMED;
}
size_t nvfs_image_size(const struct nvfs *fs)
{
	size_t n = 24;
	for (unsigned i = 0; i < NVFS_FILES; i++) if (fs->files[i].used) n += 8 + ((strlen(fs->files[i].path) + 3) & ~3U) + ((fs->files[i].size + 3) & ~3U);
	return n;
}
int nvfs_image(const struct nvfs *fs, u8 *out, size_t cap)
{
	size_t at = 24, total = nvfs_image_size(fs); u32 count = 0; int last = -1;
	if (cap < total) return -NVFS_FULL;
	memset(out, 0, total);
	/* In the order of the names, as the reader of the image requires. */
	for (;;) {
		int best = -1;
		for (unsigned i = 0; i < NVFS_FILES; i++) {
			if (!fs->files[i].used) continue;
			if (last >= 0 && strcmp(fs->files[i].path, fs->files[last].path) <= 0) continue;
			if (best < 0 || strcmp(fs->files[i].path, fs->files[best].path) < 0) best = (int)i;
		}
		if (best < 0) break;
		{
			const struct nvfs_file *f = &fs->files[best]; u32 pn = (u32)strlen(f->path);
			wr(out + at, pn); wr(out + at + 4, f->size); at += 8; memcpy(out + at, f->path, pn); at += (pn + 3) & ~3U;
			if (f->size) memcpy(out + at, f->data, f->size);
			at += (f->size + 3) & ~3U;
		}
		last = best; count++;
	}
	memcpy(out, "A22XNVS1", 8); wr(out + 8, 1); wr(out + 12, count); wr(out + 16, (u32)total); wr(out + 20, fnv(out + 24, total - 24));
	return at == total ? 0 : -NVFS_MALFORMED;
}

/* --- replies ------------------------------------------------------------ */
struct reply { u8 *out; size_t cap, n; int bad; };
static void arg(struct reply *r, const void *p, u32 len)
{
	u32 pad = (len + 3) & ~3U;
	if (r->bad || r->n + 4 + pad > r->cap) { r->bad = 1; return; }
	wr(r->out + r->n, len); r->n += 4; if (len) memcpy(r->out + r->n, p, len); memset(r->out + r->n + len, 0, pad - len); r->n += pad;
}
static void word(struct reply *r, u32 v) { u8 b[4]; wr(b, v); arg(r, b, 4); }
static int finish(struct reply *r, const u8 *q, u32 first8, u32 argc, size_t *outn)
{
	if (r->bad) return -NVFS_FULL;
	wr(r->out, 0); wr(r->out + 4, (u32)r->n); wr(r->out + 8, first8); wr(r->out + 12, rd(q + 12)); wr(r->out + 16, rd(q + 16) | 0xffff0000U); wr(r->out + 20, argc);
	*outn = r->n; return 1;
}

static int open_file(struct nvfs *fs, const char *path, u32 flags, int *file)
{
	int i = find(fs, path);
	if (flags & ~(u32)F_KNOWN) return -NVFS_UNSUPPORTED;
	if (flags & F_DIR) { if (i >= 0 || !is_dir(fs, path)) return E_NOT_FOUND; *file = DIR_HANDLE; return 0; }
	if (i < 0) {
		if (!(flags & (F_CREATE | F_CREATE_ALWAYS)) || (flags & F_READ_ONLY) || !writable(path) || is_dir(fs, path)) { fs->missing++; return E_NOT_FOUND; }
		i = create(fs, path); if (i < 0) return -NVFS_FULL;
		fs->files[i].created = fs->files[i].changed = 1; fs->created++;
	} else if ((flags & F_CREATE_ALWAYS) && !(flags & F_READ_ONLY)) {
		struct nvfs_file *f = &fs->files[i]; if (f->size) { memset(f->data, 0, f->size); f->size = 0; f->changed = 1; }
	}
	*file = i; return 0;
}
static u32 read_at(const struct nvfs_file *f, u32 offset, u8 *out, u32 count)
{
	u32 left = offset < f->size ? f->size - offset : 0; if (count > left) count = left;
	if (count) memcpy(out, f->data + offset, count);
	return count;
}

static u8 scratch[NVFS_IO_MAX];

static int handle_request(struct nvfs *fs, const u8 *q, size_t n, u32 first8, u8 *out, size_t cap, size_t *outn)
{
	struct { const u8 *p; u32 n; } a[3]; struct reply r = { out, cap, 24, 0 };
	u32 op, argc; size_t at = 24; char path[NVFS_PATH], other[NVFS_PATH]; struct nvfs_handle *h = NULL; u32 hid = 0;
	if (n < 24 || n > NVFS_FRAME || cap < NVFS_FRAME || rd(q) || rd(q + 4) != n || (rd(q + 8) & 0xffff) != 14) return -NVFS_MALFORMED;
	op = rd(q + 16); argc = rd(q + 20); fs->last_op = op; if (argc > 3) return -NVFS_MALFORMED;
	for (u32 i = 0; i < argc; i++) {
		u32 z, pad; if (n - at < 4) return -NVFS_MALFORMED;
		z = rd(q + at); at += 4; pad = (z + 3) & ~3U; if (z > n - at || pad > n - at) return -NVFS_MALFORMED;
		a[i].p = q + at; a[i].n = z; at += pad;
	}
	if (at != n) return -NVFS_MALFORMED;
	memset(out, 0, 24);
	switch (op) {
	case OP_SEEK: case OP_READ: case OP_WRITE: case OP_CLOSE: case OP_SIZE:
		if (!argc || a[0].n != 4) return -NVFS_MALFORMED;
		hid = rd(a[0].p); if (hid && hid <= NVFS_HANDLES && fs->handles[hid - 1].file != -1) h = &fs->handles[hid - 1];
		break;
	case OP_CONTROL: case OP_DISKINFO: break;
	default:
		if (!argc) return -NVFS_MALFORMED;
		{ int rc = get_path(a[0].p, a[0].n, path); if (rc) return rc; }
		memcpy(fs->last_name, path, NVFS_PATH);
	}
	switch (op) {
	case OP_OPEN: {
		int file, rc; u32 slot;
		if (argc != 2 || a[1].n != 4) return -NVFS_MALFORMED;
		rc = open_file(fs, path, rd(a[1].p), &file); if (rc == -NVFS_UNSUPPORTED || rc == -NVFS_FULL) return rc;
		if (rc) { word(&r, (u32)rc); return finish(&r, q, first8, 1, outn); }
		for (slot = 0; slot < NVFS_HANDLES && fs->handles[slot].file != -1; slot++) {}
		if (slot == NVFS_HANDLES) return -NVFS_FULL;
		fs->handles[slot] = (struct nvfs_handle){ file, 0, rd(a[1].p) };
		word(&r, slot + 1); return finish(&r, q, first8, 1, outn);
	}
	case OP_CLOSE:
		if (argc != 1) return -NVFS_MALFORMED;
		if (h) h->file = -1;
		word(&r, h ? 0 : (u32)E_BAD_HANDLE); return finish(&r, q, first8, 1, outn);
	case OP_SIZE:
		if (argc != 1) return -NVFS_MALFORMED;
		if (!h || h->file < 0) { word(&r, (u32)E_BAD_HANDLE); word(&r, 0); }
		else { word(&r, 0); word(&r, fs->files[h->file].size); }
		return finish(&r, q, first8, 2, outn);
	case OP_SEEK: {
		s32 off; u32 whence; long long to;
		if (argc != 3 || a[1].n != 4 || a[2].n != 4) return -NVFS_MALFORMED;
		off = (s32)rd(a[1].p); whence = rd(a[2].p); if (whence > 2) return -NVFS_UNSUPPORTED;
		if (!h || h->file < 0) { word(&r, (u32)E_BAD_HANDLE); return finish(&r, q, first8, 1, outn); }
		to = (long long)off + (whence == 0 ? 0 : whence == 1 ? (long long)h->offset : (long long)fs->files[h->file].size);
		if (to < 0 || to > NVFS_FILE_MAX) return -NVFS_UNSUPPORTED;
		h->offset = (u32)to; word(&r, (u32)to); return finish(&r, q, first8, 1, outn);
	}
	case OP_READ: {
		u32 count, got = 0;
		if (argc != 2 || a[1].n != 4) return -NVFS_MALFORMED;
		count = rd(a[1].p); if (count > NVFS_IO_MAX) return -NVFS_UNSUPPORTED;
		if (!h || h->file < 0) { word(&r, (u32)E_BAD_HANDLE); word(&r, 0); arg(&r, scratch, 0); return finish(&r, q, first8, 3, outn); }
		got = read_at(&fs->files[h->file], h->offset, scratch, count); h->offset += got;
		word(&r, 0); word(&r, got); arg(&r, scratch, got); return finish(&r, q, first8, 3, outn);
	}
	case OP_WRITE: {
		struct nvfs_file *f; u32 count;
		if (argc != 3 || a[2].n != 4 || rd(a[2].p) != a[1].n) return -NVFS_MALFORMED;
		count = a[1].n;
		if (!h || h->file < 0 || (h->flags & F_READ_ONLY)) { word(&r, (u32)E_BAD_HANDLE); word(&r, 0); return finish(&r, q, first8, 2, outn); }
		f = &fs->files[h->file];
		if (count) {
			if (h->offset > NVFS_FILE_MAX - count || reserve(fs, f, h->offset + count)) return -NVFS_FULL;
			if (memcmp(f->data + h->offset, a[1].p, count) || h->offset + count > f->size) f->changed = 1;
			memcpy(f->data + h->offset, a[1].p, count); h->offset += count; if (h->offset > f->size) f->size = h->offset; fs->writes++;
		}
		word(&r, 0); word(&r, count); return finish(&r, q, first8, 2, outn);
	}
	case OP_COMPOUND: {
		/* One request for open, size, seek, read and close; the mask says which. */
		u32 mask, flags, offset, count, done = 0, size = 0, got = 0; int file, rc; u8 head[8];
		if (argc != 2 || a[1].n != 40) return -NVFS_MALFORMED;
		mask = rd(a[1].p); flags = rd(a[1].p + 12); offset = rd(a[1].p + 20); count = rd(a[1].p + 32);
		if (!(mask & 1) || (mask & ~31U) || count > NVFS_IO_MAX || offset > NVFS_FILE_MAX || (flags & ~(u32)(F_KNOWN & ~(F_DIR | F_CREATE | F_CREATE_ALWAYS)))) return -NVFS_UNSUPPORTED;
		rc = open_file(fs, path, flags | F_READ_ONLY, &file); if (rc == -NVFS_UNSUPPORTED || rc == -NVFS_FULL) return rc;
		if (!rc) { const struct nvfs_file *f = &fs->files[file]; done = mask; size = f->size; if (mask & 8) got = read_at(f, (mask & 4) ? offset : 0, scratch, count); }
		wr(head, done); wr(head + 4, (u32)rc); arg(&r, head, 8); word(&r, size); word(&r, got); arg(&r, scratch, got);
		return finish(&r, q, first8, 4, outn);
	}
	case OP_ATTR:
		if (argc != 1) return -NVFS_MALFORMED;
		word(&r, is_dir(fs, path) ? ATTR_DIR : find(fs, path) >= 0 ? ATTR_FILE : (u32)E_NOT_FOUND); return finish(&r, q, first8, 1, outn);
	case OP_DELETE: {
		int i = find(fs, path);
		if (argc != 1) return -NVFS_MALFORMED;
		if (i < 0 || !writable(path)) { word(&r, (u32)E_NOT_FOUND); return finish(&r, q, first8, 1, outn); }
		for (unsigned k = 0; k < NVFS_HANDLES; k++) if (fs->handles[k].file == i) return -NVFS_UNSUPPORTED;
		drop(fs, i); fs->deleted++; word(&r, 0); return finish(&r, q, first8, 1, outn);
	}
	case OP_MKDIR:
		if (argc != 1) return -NVFS_MALFORMED;
		if (find(fs, path) >= 0) { word(&r, (u32)E_EXISTS); return finish(&r, q, first8, 1, outn); }
		if (!writable(path) || add_dir(fs, path)) return -NVFS_UNSUPPORTED;
		word(&r, 0); return finish(&r, q, first8, 1, outn);
	case OP_DETAIL: {
		/* Times of a file. Stock only ever showed a missing one: -9 and 24 zeros. */
		static const u8 zero[24];
		if (argc != 1) return -NVFS_MALFORMED;
		if (find(fs, path) >= 0 || is_dir(fs, path)) return -NVFS_UNSUPPORTED;
		word(&r, (u32)E_NOT_FOUND); arg(&r, zero, 24); return finish(&r, q, first8, 2, outn);
	}
	case OP_COPYFILE: {
		int s, d; struct nvfs_file *sf, *df;
		if (argc != 3 || a[2].n != 4 || rd(a[2].p) != 1) return -NVFS_UNSUPPORTED;
		{ int rc = get_path(a[1].p, a[1].n, other); if (rc) return rc; }
		s = find(fs, path); if (s < 0 || !strcmp(path, other) || !writable(other)) return -NVFS_UNSUPPORTED;
		d = find(fs, other); if (d < 0) { d = create(fs, other); if (d < 0) return -NVFS_FULL; fs->files[d].created = 1; }
		sf = &fs->files[s]; df = &fs->files[d]; if (reserve(fs, df, sf->size ? sf->size : 1)) return -NVFS_FULL;
		if (df->size != sf->size || memcmp(df->data, sf->data, sf->size)) df->changed = 1;
		memcpy(df->data, sf->data, sf->size); df->size = sf->size; word(&r, 0); return finish(&r, q, first8, 1, outn);
	}
	case OP_DISKINFO: {
		/* The size of the drive in 512-byte units of 8, as stock reports its settings partition
		 * (statfs of the mounted nvdata). From the image; unknown: an error reply. */
		u8 info[84];
		if (argc != 2 || a[1].n != 4) return -NVFS_MALFORMED;
		if (!fs->blocks) return -NVFS_UNSUPPORTED;
		memset(info, 0, sizeof(info)); wr(info + 48, 512); wr(info + 52, 8); wr(info + 56, fs->blocks); wr(info + 64, 512);
		word(&r, 0); arg(&r, info, sizeof(info)); return finish(&r, q, first8, 2, outn);
	}
	case OP_CONTROL:
		if (argc) return -NVFS_UNSUPPORTED;
		word(&r, 0); return finish(&r, q, first8, 1, outn);
	default:
		return -NVFS_UNSUPPORTED;
	}
}

/* An error reply to a request which cannot be served: the return code, and
 * the other words of the operation's reply as zeros, in the same shape as
 * the replies above give for a bad handle or a missing file. An operation
 * which is not known here gets the general error alone, as from the vendor's
 * server; its format is not guessed. */
static int refuse(struct nvfs *fs, const u8 *h, int reason, u32 first8, u8 *out, size_t cap, size_t *outn)
{
	static const u8 zero[84];
	struct reply r = { out, cap, 24, 0 }; u32 op = rd(h + 16), code = (u32)(reason == NVFS_MALFORMED ? E_PARAM : E_GENERAL), argc;
	if (cap < NVFS_FRAME) return -NVFS_FULL;
	memset(out, 0, 24);
	switch (op) {
	case OP_SIZE: case OP_WRITE: word(&r, code); word(&r, 0); argc = 2; break;
	case OP_READ: word(&r, code); word(&r, 0); arg(&r, zero, 0); argc = 3; break;
	case OP_COMPOUND: { u8 head[8]; wr(head, 0); wr(head + 4, code); arg(&r, head, 8); word(&r, 0); word(&r, 0); arg(&r, zero, 0); argc = 4; break; }
	case OP_DETAIL: word(&r, code); arg(&r, zero, 24); argc = 2; break;
	case OP_DISKINFO: word(&r, code); arg(&r, zero, 84); argc = 2; break;
	case OP_OPEN: case OP_CLOSE: case OP_SEEK: case OP_ATTR: case OP_DELETE: case OP_MKDIR: case OP_COPYFILE: case OP_CONTROL:
		word(&r, code); argc = 1; break;
	default: word(&r, (u32)E_GENERAL); argc = 1; break;
	}
	fs->refused++; fs->last_refused_op = op; fs->last_reason = (u32)reason;
	return finish(&r, h, first8, argc, outn);
}

int nvfs_request(struct nvfs *fs, const u8 *q, size_t n, u32 first8, u8 *out, size_t cap, size_t *outn)
{
	int rc; const u8 *h = q;
	if (!fs || !q || !out || !outn || n < 24) return -NVFS_MALFORMED;
	*outn = 0; fs->requests++;
	/* A long WRITE arrives as several frames: the header of each one repeats,
	 * the bodies follow one another. */
	if (rd(q) == 0x80000000U || fs->assembly_parts || fs->discard) {
		u32 body = (u32)n - 20, more = rd(q) == 0x80000000U;
		if ((rd(q) && !more) || rd(q + 4) != n || n <= 20) { h = NULL; rc = -NVFS_MALFORMED; }
		else if (fs->discard) {
			if (more) return 0;
			h = fs->assembly; rc = -(int)fs->discard; fs->discard = 0;
		} else {
			if (!fs->assembly) { fs->assembly = fs->alloc(NVFS_FRAME); if (!fs->assembly) return -NVFS_FULL; }
			rc = 0;
			if (!fs->assembly_parts) { memcpy(fs->assembly, q, 20); wr(fs->assembly, 0); fs->assembly_size = 20; }
			else if (memcmp(fs->assembly + 12, q + 12, 8) || (rd(fs->assembly + 8) & 0xffff) != (rd(q + 8) & 0xffff)) rc = -NVFS_MALFORMED;
			if (!rc && (fs->assembly_size + body > NVFS_FRAME || fs->assembly_parts >= 8)) rc = -NVFS_FULL;
			if (rc) {
				fs->assembly_parts = 0; h = fs->assembly;
				if (more) { fs->discard = (u32)-rc; return 0; }
			} else {
				memcpy(fs->assembly + fs->assembly_size, q + 20, body); fs->assembly_size += body; fs->assembly_parts++;
				if (more) return 0;
				wr(fs->assembly + 4, fs->assembly_size); fs->assembly_parts = 0; h = fs->assembly;
				rc = handle_request(fs, fs->assembly, fs->assembly_size, first8, out, cap, outn);
			}
		}
	} else rc = handle_request(fs, q, n, first8, out, cap, outn);
	/* A file request (channel 14) which cannot be served is answered with an error. */
	if (rc < 0 && h && !rd(h) && (rd(h + 8) & 0xffff) == 14) rc = refuse(fs, h, -rc, first8, out, cap, outn);
	if (rc < 0) { fs->unsupported++; fs->last_reason = (u32)-rc; }
	return rc;
}
