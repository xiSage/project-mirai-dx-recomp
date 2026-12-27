//! The generated code calls guest functions as C functions and recomp.h unwinds when it gets
//! within 1 MiB of the host stack's limit, so the guest needs a stack far deeper than the one a
//! desktop gives a process by default. The window now runs on the main thread (SDL requires it),
//! which is why the main thread, not a spawned guest thread, has to carry it.

fn main() {
    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    match target.as_str() {
        "windows" => println!("cargo:rustc-link-arg-bin=mirai-host=/STACK:67108864"),
        "linux" | "android" => {
            println!("cargo:rustc-link-arg-bin=mirai-host=-Wl,-z,stack-size=67108864")
        }
        "macos" => println!("cargo:rustc-link-arg-bin=mirai-host=-Wl,-stack_size,0x4000000"),
        _ => {}
    }
}
