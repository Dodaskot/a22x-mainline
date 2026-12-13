# SPDX-License-Identifier: GPL-2.0-only
# Append to the driver's Kbuild/Makefile. GNU as .incbin is invisible to CPP.
a22x_local_service_table := $(abspath $(src)/service_table.bin)
AFLAGS_service_table.o += -DA22X_LOCAL_SERVICE_TABLE='"$(a22x_local_service_table)"'
$(obj)/service_table.o: $(a22x_local_service_table)
