fn main() {
    // flutter_rust_bridge's codegen expands the crate with `--cfg frb_expand`.
    println!("cargo::rustc-check-cfg=cfg(frb_expand)");
}
