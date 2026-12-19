// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_ims_net::{run, Exit, Mode};
use std::process::ExitCode;

fn main() -> ExitCode {
    // All outcomes are coarse exit codes. Panic diagnostics must never
    // include link state or private parameters.
    std::panic::set_hook(Box::new(|_| {}));
    let runtime = std::env::var_os("A22X_RUNTIME");
    let selection = Mode::select(runtime.as_deref(), std::env::args_os().skip(1));
    ExitCode::from(selection.map_or(Exit::Usage, run) as u8)
}
