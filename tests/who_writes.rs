//! The scheduler has another process find out what a process writes to.

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};

use smartqueue::mac::{open, proc};
use smartqueue::ports::Ident;

const PROGRAM: &str = env!("CARGO_BIN_EXE_smartqueue");

#[test]
fn a_child_finds_out_who_writes_to_what() {
    let path = std::env::temp_dir().join(format!("open-files-{}", std::process::id()));
    let file = std::fs::File::create(&path).unwrap();
    let there = file.metadata().unwrap();
    // It ends by itself as soon as its input does.
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(file)
        .spawn()
        .unwrap();
    let who = proc::find(child.id() as i32).unwrap().ident;
    let nobody = Ident {
        pid: who.pid,
        unique: who.unique + 1,
    };
    let ask = |who| open::ask(Path::new(PROGRAM), who);
    let (answer, other) = (ask(&who), ask(&nobody));
    drop(child.stdin.take());
    child.wait().unwrap();
    std::fs::remove_file(&path).unwrap();

    let (answer, other) = (answer.unwrap(), other.unwrap());
    let this = (there.dev() as u32, there.ino());
    assert!(answer.files.contains(&this) && answer.is_all, "{answer:?}");
    // The number belongs to somebody else by now.
    assert!(other.files.is_empty(), "{other:?}");
}
