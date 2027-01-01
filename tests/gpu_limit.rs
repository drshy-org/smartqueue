//! The scheduler has another process load Metal.

use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use smartqueue::mac::gpu;

const PROGRAM: &str = env!("CARGO_BIN_EXE_smartqueue");

/// One after the other, because only one process is asked at a time.
#[test]
fn a_child_reads_the_limit() {
    let output = Command::new(PROGRAM).arg("gpu-limit").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let printed: u64 = text.trim().parse().unwrap();
    assert!(printed > 0);

    assert_eq!(gpu::ask_child(Path::new(PROGRAM)).unwrap(), printed);

    let missing = gpu::ask_child(Path::new("/no/such/program")).unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::NotFound);
    // Prints "gpu-limit" and is content with that.
    let nonsense = gpu::ask_child(Path::new("/bin/echo")).unwrap_err();
    assert!(nonsense.to_string().contains("gpu-limit"), "{nonsense}");
}
