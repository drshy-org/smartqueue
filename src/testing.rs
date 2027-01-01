//! Helpers for unit tests.

use std::path::{Path, PathBuf};

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "{}-{tag}-{}",
            crate::name::NAME,
            crate::mac::sys::random_id()
        ));
        std::fs::create_dir(&path).expect("a new temporary folder");
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// End a process that a test has started, and collect it.
pub fn end(child: &mut std::process::Child) {
    if let Some(found) = crate::mac::proc::find(child.id() as i32) {
        end_process(&found.ident);
    }
    child.wait().unwrap();
}

/// End a child, or a child of a child, of this very process.
pub fn end_process(who: &crate::ports::Ident) {
    use crate::mac::{proc, signal, sys};
    let own = std::process::id() as i32;
    let ours = signal::Ours {
        boot_id: sys::boot_id().unwrap(),
        since: proc::find(own).unwrap().ident.unique,
        processes: [who.clone()].into(),
        coalitions: proc::coalition(own).into_iter().collect(),
        came_from: Default::default(),
    };
    let log = Path::new("/dev/null");
    signal::send(&ours, who, libc::SIGKILL, "end of a test", log);
}
