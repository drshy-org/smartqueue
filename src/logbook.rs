//! What the scheduler has to say for itself: a file that does not grow for
//! ever, written by a thread of its own, so that a slow disk holds nobody up.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::Duration;

use crate::mac::clock::SystemClock;
use crate::mac::disk;
use crate::ports::Clock;

/// So many files of this size are kept.
const KEPT: u32 = 5;
const MOST: u64 = 10 << 20;
/// If so many lines are waiting for the disk, more of them do not help.
const WAITING: usize = 1_000;

enum Note {
    Line(String),
    /// Tell when everything before this has been written.
    Written(Sender<()>),
}

static BOOK: OnceLock<SyncSender<Note>> = OnceLock::new();

/// Everything goes to this file from now on, and to the terminal as well if
/// `aloud`. Also what the program says when it crashes.
pub fn open(path: PathBuf, aloud: bool) -> io::Result<()> {
    let (tell, notes) = sync_channel(WAITING);
    if BOOK.set(tell).is_err() {
        return Err(io::Error::other("the log is open already"));
    }
    std::thread::Builder::new()
        .name("log".into())
        .spawn(move || write(&notes, &path, aloud))?;
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |crash| {
        line(&format!("crashed: {crash}"));
        finish();
        if aloud {
            usual(crash);
        }
    }));
    Ok(())
}

/// If it cannot be written it is lost. That must not stop anybody. Before the
/// file is open it goes to the terminal, or to wherever launchd was told to
/// keep it.
pub fn line(text: &str) {
    let text = format!("{} {text}\n", SystemClock.wall_ms());
    match BOOK.get() {
        Some(tell) => drop(tell.try_send(Note::Line(text))),
        None => drop(io::stderr().write_all(text.as_bytes())),
    }
}

/// Wait for a moment until the last lines are written.
pub fn finish() {
    let (tell, written) = channel();
    if let Some(book) = BOOK.get()
        && book.try_send(Note::Written(tell)).is_ok()
    {
        let _ = written.recv_timeout(Duration::from_secs(1));
    }
}

fn write(notes: &Receiver<Note>, path: &Path, aloud: bool) {
    for note in notes {
        match note {
            Note::Line(line) => {
                if aloud {
                    let _ = io::stderr().write_all(line.as_bytes());
                }
                let _ = rotate(path, MOST);
                let _ = disk::append(path, line.as_bytes());
            }
            Note::Written(tell) => {
                let _ = tell.send(());
            }
        }
    }
}

/// `x.log` becomes `x.1.log` once it is full, and so on. The oldest is dropped.
/// Whoever opens the file anew for each line notices nothing.
pub fn rotate(path: &Path, most: u64) -> io::Result<()> {
    match fs::metadata(path) {
        Ok(file) if file.len() >= most => {}
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    let old = |n: u32| {
        let ending = path.extension().unwrap_or_default().to_string_lossy();
        path.with_extension(format!("{n}.{ending}"))
    };
    for n in (1..KEPT - 1).rev() {
        match fs::rename(old(n), old(n + 1)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    fs::rename(path, old(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn a_full_file_makes_room_and_the_oldest_is_dropped() {
        let folder = TempDir::new("rotate");
        let path = folder.path().join("signals.jsonl");
        rotate(&path, 10).unwrap();
        for n in 0..8 {
            disk::append(&path, format!("line {n}\n").as_bytes()).unwrap();
            rotate(&path, 10).unwrap();
            disk::append(&path, b"more\n").unwrap();
            rotate(&path, 10).unwrap();
        }
        let mut names: Vec<_> = fs::read_dir(folder.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        let expected = [
            "signals.1.jsonl",
            "signals.2.jsonl",
            "signals.3.jsonl",
            "signals.4.jsonl",
        ];
        assert_eq!(names, expected);
        let read = |name: &str| fs::read_to_string(folder.path().join(name)).unwrap();
        assert_eq!(read(expected[0]), "line 7\nmore\n");
        assert_eq!(read(expected[3]), "line 4\nmore\n");
    }
}
