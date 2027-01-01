//! Keeping the Mac from going to sleep because nobody touches it.

use std::ffi::CString;
use std::io;

use super::cf::{CfRef, Owned};
use crate::name::NAME;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(kind: CfRef, level: u32, name: CfRef, id: *mut u32) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

/// While this is held, the Mac stays awake although nobody touches it. The
/// screen may still go dark, and closing the lid or choosing "Sleep" still
/// works. If this process ends in whatever way, macOS forgets the wish.
#[derive(Debug)]
pub struct Awake {
    id: u32,
}

impl Awake {
    pub fn new() -> io::Result<Self> {
        const ON: u32 = 255;
        let kind = Owned::text(c"PreventUserIdleSystemSleep")?;
        // Whoever wonders why the Mac does not sleep finds this name in
        // `pmset -g assertions` and in Activity Monitor.
        let name = CString::new(format!("{NAME}: there are jobs to do"))
            .expect("the program's name has no NUL");
        let name = Owned::text(&name)?;
        let mut id = 0;
        // SAFETY: both texts live until the end of this function.
        let rc =
            unsafe { IOPMAssertionCreateWithName(kind.as_ref(), ON, name.as_ref(), &raw mut id) };
        if rc != 0 {
            return Err(io::Error::other(format!(
                "macOS does not promise to stay awake: error {rc:#x}"
            )));
        }
        Ok(Awake { id })
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: the number came from macOS and is given back only here.
        unsafe { IOPMAssertionRelease(self.id) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What macOS lists for this very process.
    fn listed() -> Vec<String> {
        let output = std::process::Command::new("/usr/bin/pmset")
            .args(["-g", "assertions"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let own = format!("pid {}(", std::process::id());
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let lines = text.lines().filter(|line| line.contains(&own));
        lines.map(str::to_owned).collect()
    }

    #[test]
    fn macos_lists_it_while_it_is_held_and_not_after() {
        assert_eq!(listed(), Vec::<String>::new());
        let awake = Awake::new().unwrap();
        let lines = listed();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("PreventUserIdleSystemSleep"), "{lines:?}");
        assert!(lines[0].contains(NAME), "{lines:?}");
        drop(awake);
        assert_eq!(listed(), Vec::<String>::new());
    }
}
