fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Allow hardened-runtime signed `hack-vmm` binaries to resolve sibling
        // `libkrunfw.5.dylib` staged beside the executable without relying on
        // `DYLD_LIBRARY_PATH` (which macOS hardened runtime ignores).
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path");
    }
}
