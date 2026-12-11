//! mola-api-server: 조립만 한다. 로직은 crates/core와 crates/parts에 둔다.

fn main() {
    println!("mola-api-server {}", env!("CARGO_PKG_VERSION"));
}
