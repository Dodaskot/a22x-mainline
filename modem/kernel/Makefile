# n103 (W06 step 1): the owner of the first start (owner/, the former modules
# a22x_ccci_memory_prep and a22x_ccci_first_hs1) is linked into this module.
# The module is named a22x_ccci_modem: power-restore.ko refuses to restore the
# modem's rails while a module named a22x_ccci_runtime_probe or
# a22x_ccci_first_hs1 is loaded, and this one is loaded before that restore.
# owner/start/hs1.c is the same file as hs1.c and is not built twice.
# n104 (W06 step 2): cold/ is the former cold-initializer.ko (a22x_ccb_cold_init);
# its builder of the CCB image is ccb_kernel.c's (the same function).
# n105 (W06 step 3): power/ is the former power-restore.ko (a22x_mt6315_restore),
# its init the module's init (stage "power"). It no longer watches modules by
# name: the stages tell it (a22x_power_stage_event).
# n106 (W06 step 4): the module is named a22x_modem and is the platform driver
# a22x_modem of the one node "mediatek,mddriver" (platform.c). Its probe only
# reads the node and makes the stage control; the stages stay the starter's.
obj-m += a22x_modem.o
a22x_modem-y := \
	main_switch_ccb.o nvfs.o q0_ctl.o \
	ccb_kernel.o ccb_transaction.o ccb_diag.o \
	publish.o consys_profile.o ccism_profile.o t01b_profile.o \
	runtime.o hs1.o a22x_ccci_mpu.o rx.o rpc_tx.o \
	gpio_service.o board_service.o rpc_send.o \
	ee_init.o clearq.o md_ex.o nr_core.o sp16_core.o peer_core.o \
	owner/prep/main.o owner/prep/memory.o owner/prep/a22x_ccci_clear_plan.o \
	owner/prep/a22x_ccci_ring_layout.o \
	owner/start/main.o owner/start/window.o \
	cold/cold_init_adapter.o cold/core/ccb_prestart.o cold/core/ccb_cold.o \
	power/mt6315_restore.o power/pmif_read_core.o power/pmif_write_core.o \
	power/restore_order_core.o power/off_gate.o power/c18_edge_core.o \
	platform.o
CFLAGS_main_switch_ccb.o += -include $(src)/load_only_params.h
