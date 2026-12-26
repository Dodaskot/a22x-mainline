/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCB_DIAG_H
#define A22X_CCB_DIAG_H
#include "ccb_transaction.h"
#include "publish.h"
#include <linux/io.h>
#include <linux/fs.h>
struct device_node;
struct dentry;
struct resource;
struct a22x_ccb_diag;
struct ccb_evidence_file { struct a22x_ccb_diag *diag; unsigned int index; };
/* BSS lifetime of main's state outlives all fops references (THIS_MODULE). */
struct a22x_ccb_diag {
 struct ccb_transaction tx;
 struct ccb_ops ops;
 struct ccb_guard admission_guard;
 struct device_node *node;
 int (*guard_device)(struct device_node *);
 const struct a22x_publish_io *io;
 bool begun, owned, resource_owned, mapped, files_ready, finalized;
 bool publish_called, observer_called;
 int begin_error, boundary_errno;
 u32 legacy_pending, legacy_busy;
 struct a22x_publish_result pub;
 void __iomem *map;
 struct resource *resource;
 struct dentry *files[6];
 struct ccb_evidence_file evidence[6];
 char status[8192];
 size_t status_len;
};
int a22x_ccb_diag_begin(struct a22x_ccb_diag *,struct device_node *,struct dentry *,
 const struct a22x_publish_io *,int (*)(struct device_node *),bool,
 const void *,size_t,const void *,size_t,size_t);
void a22x_ccb_diag_stopped(struct a22x_ccb_diag *,const struct a22x_publish_io *,
 bool,bool,bool,int,u32,u32,const struct a22x_publish_result *);
void a22x_ccb_diag_release(struct a22x_ccb_diag *);
#endif
