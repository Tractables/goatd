//! Set the shared library's install name on macOS and SONAME on Linux so a
//! binary linked against it records the library name rather than the build
//! directory path.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libgoatd_c.dylib");
        }
        Ok("linux") => {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libgoatd_c.so");
        }
        _ => {}
    }
}
