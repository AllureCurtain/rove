//! Native entry point for the isolated GPUI probe. The browser loads the library.

#[cfg(not(target_family = "wasm"))]
fn main() {
    rove_gpui_probe::run();
}

#[cfg(target_family = "wasm")]
fn main() {}
