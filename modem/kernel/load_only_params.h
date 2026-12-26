/* SPDX-License-Identifier: GPL-2.0-only */ /* Load-time arguments remain intact; status is exposed by debugfs. */
#include <linux/module.h>
#undef module_param
#define module_param(name, type, perm) module_param_named(name, name, type, 0)
