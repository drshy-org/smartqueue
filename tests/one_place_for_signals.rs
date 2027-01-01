//! Nothing may signal a process except through the checks in `mac::signal`.

use std::process::Command;

fn check(option: &[&str]) {
    let output = Command::new("/usr/bin/python3")
        .args(["-I", "scripts/check_signals.py"])
        .args(option)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn the_check_notices_what_it_should() {
    check(&["--test"]);
}

#[test]
fn there_is_only_one_place() {
    check(&[]);
}
