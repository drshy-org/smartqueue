//! Says in one sentence what is wrong if this is built for anything but a Mac with
//! Apple silicon. Without it there would be a long list of errors.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let target = |what: &str| std::env::var(format!("CARGO_CFG_TARGET_{what}")).unwrap_or_default();
    if target("OS") != "macos" || target("ARCH") != "aarch64" {
        println!(
            "cargo::error=SmartQueue only runs on a Mac with Apple silicon (macOS 14 or later). \
             This is {} on {}.",
            target("OS"),
            target("ARCH")
        );
    }
}
