#![cfg_attr(feature = "axstd", no_std)]
#![cfg_attr(feature = "axstd", no_main)]

#[cfg(feature = "axstd")]
use axstd::println;

#[cfg_attr(feature = "axstd", no_mangle)]
fn main() {
    // ANSI escape sequence: bright cyan foreground, reset at the end of line.
    println!("\x1b[1;36m[WithColor]: Hello, Arceos!\x1b[0m");
}
