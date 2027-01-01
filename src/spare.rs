//! Room that is set aside for the ledger. If the disk is full, this file goes,
//! and what is going on can still be written down.

use std::fs;
use std::io;
use std::path::PathBuf;

use crate::mac::disk;
use crate::paths::Home;

pub const SPARE_MB: u64 = 64;

#[cfg(test)]
thread_local! {
    pub static PRETENDED_FREE_MB: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

#[derive(Clone, Debug)]
pub struct Spare(PathBuf);

impl Spare {
    pub fn new(home: &Home) -> Self {
        Spare(home.spare())
    }

    fn free_mb(&self) -> io::Result<u64> {
        // Only for tests: a disk cannot really be filled here.
        #[cfg(test)]
        if let Some(mb) = PRETENDED_FREE_MB.get() {
            return Ok(mb);
        }
        Ok(disk::space(self.0.parent().unwrap_or(&self.0))?.free_mb)
    }

    /// Something could not be written. If that is because the disk is full,
    /// make room. Returns whether it is worth another try.
    pub fn give_up(&self) -> bool {
        if !self.free_mb().is_ok_and(|mb| mb < SPARE_MB) {
            return false;
        }
        // Whoever was setting it aside may have ended half-way.
        let files = [&self.0, &self.half()].map(|file| fs::remove_file(file).is_ok());
        files.contains(&true)
    }

    fn half(&self) -> PathBuf {
        self.0.with_extension("tmp")
    }

    /// Set the room aside, as soon as at least `line_mb` stay free all the
    /// same. Takes a moment, so not for a thread that others wait for.
    pub fn restore(&self, line_mb: u64) -> io::Result<()> {
        if self.0.exists() || self.free_mb()? < line_mb.saturating_add(SPARE_MB) {
            return Ok(());
        }
        let tmp = self.half();
        let done = disk::fill(&tmp, SPARE_MB << 20).and_then(|()| fs::rename(&tmp, &self.0));
        if done.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn it_is_only_there_while_there_is_room_enough() {
        let folder = TempDir::new("spare");
        let home = Home::new(folder.path().to_owned());
        let spare = Spare::new(&home);
        assert!(!spare.give_up(), "there is nothing to give");
        spare.restore(u64::MAX).unwrap();
        assert!(!home.spare().exists(), "somebody else needs the room more");
        spare.restore(0).unwrap();
        let taken = disk::taken(&fs::metadata(home.spare()).unwrap());
        assert!(taken >= SPARE_MB << 20, "{taken}");
        assert!(!spare.give_up(), "the disk is not full");
        assert!(home.spare().exists());
    }

    #[test]
    fn what_was_only_begun_is_given_up_as_well() {
        let folder = TempDir::new("spare-half");
        let home = Home::new(folder.path().to_owned());
        let half = folder.path().join("spare.tmp");
        fs::write(&half, "room").unwrap();
        PRETENDED_FREE_MB.set(Some(1));
        let done = Spare::new(&home).give_up();
        PRETENDED_FREE_MB.set(None);
        assert!(done && !half.exists());
    }
}
