//! Whole-file locks. A lock belongs to the open file, so a command that
//! inherits it keeps it held even after its supervisor has died.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

/// Take the lock if it is free.
pub fn try_lock(file: &File) -> io::Result<bool> {
    // SAFETY: the descriptor is open for as long as `file` is borrowed.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Is the lock held? Only asks, never takes it: taking it, even for an
/// instant, could make a supervisor that is just starting believe that the job
/// is already running.
pub fn is_held(path: &Path) -> io::Result<bool> {
    let file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    // SAFETY: zero is a valid value for every field of `flock`.
    let mut ask: libc::flock = unsafe { std::mem::zeroed() };
    ask.l_type = libc::F_WRLCK as libc::c_short;
    ask.l_whence = libc::SEEK_SET as libc::c_short;
    // SAFETY: valid descriptor and a valid struct to fill in.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &raw mut ask) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ask.l_type != libc::F_UNLCK as libc::c_short)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asking_does_not_take_the_lock() {
        let dir = crate::testing::TempDir::new("lock");
        let path = dir.path().join("job.lock");
        assert!(!is_held(&path).unwrap(), "no file means nobody holds it");
        let first = open(&path).unwrap();
        assert!(!is_held(&path).unwrap());
        assert!(try_lock(&first).unwrap());
        assert!(is_held(&path).unwrap());
        let second = open(&path).unwrap();
        assert!(!try_lock(&second).unwrap());
        drop(first);
        // A process that another test is starting right now shares our open
        // files for a fraction of a millisecond, until its program is loaded.
        // Everyone who uses these locks therefore asks again, and so do we.
        let patience = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while is_held(&path).unwrap() {
            assert!(
                std::time::Instant::now() < patience,
                "still held after it was closed"
            );
        }
        assert!(try_lock(&second).unwrap());
    }
}
