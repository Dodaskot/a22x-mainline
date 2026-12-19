//! Test executable, harness=false. The production controller and pump compile
//! against an in-memory process boundary. A real worker is never constructed.
#![forbid(unsafe_code)]
#[cfg(not(test))]
compile_error!("Compile exclusively as an isolated test");
extern crate self as a22x_ims_runtime;
pub use actual_runtime::*;
pub use owner::worker::Runtime;
pub(crate) use owner::{api, sha, support, transport};
mod owner;

fn main() -> std::io::Result<()> {
    use std::io::Read;
    let mut data = String::new();
    std::io::stdin().read_to_string(&mut data)?;
    owner::replay(&data, std::io::stdout().lock())
}
