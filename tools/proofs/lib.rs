//! Bounded checks of production parsing and path kernels.
#![cfg(kani)]
#![feature(ascii_char)]

mod overrides;
mod peer_suffix;
mod workspace;
mod yaml;

fn ascii(bytes: &[u8]) -> &str {
    bytes.as_ascii().unwrap().as_str()
}
