//! mola-node-agent: assembly only. Logic lives in crates/core and crates/parts.

fn main() {
    println!("mola-node-agent {}", env!("CARGO_PKG_VERSION"));
}
