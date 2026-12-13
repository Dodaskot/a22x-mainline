/* SPDX-License-Identifier: GPL-2.0-only */
/* Kbuild must select the qualified resource in this source directory.
 * The file is a private local input. There is intentionally no fallback. */
#ifndef A22X_LOCAL_SERVICE_TABLE
#error "missing the local service table path"
#endif
.section .rodata,"a"
.balign 8
.global svc_template_start
.global svc_template_end
svc_template_start:
.incbin A22X_LOCAL_SERVICE_TABLE
svc_template_end:
.section .note.GNU-stack,"",%progbits
