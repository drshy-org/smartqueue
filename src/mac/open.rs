//! Whose output a process writes to.
//!
//! macOS may take for ever to answer, for example if one of the files is on a
//! network drive that is gone. So a small process of its own asks, which ends
//! itself if it gets stuck, and nobody has to signal it. It is asked about one
//! process at a time, so one that cannot be read does not hide the others.

use std::ffi::c_void;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::helper::Helper;
use super::{proc, sys};
use crate::paths::JobDir;
use crate::ports::Ident;

/// The hidden subcommand that asks.
pub const VERB: &str = "open-files";

const STUCK_SECS: u32 = 2;
/// Longer than that, so what it has found until then is not lost.
const PATIENCE: Duration = Duration::from_secs(4);
/// The last line of a complete answer.
const ALL: &str = "all";

/// The number of the disk, and that of the file on it.
pub type FileId = (u32, u64);

/// What a process has open for writing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub files: Vec<FileId>,
    /// If not, there may be more: macOS did not answer in time.
    pub is_all: bool,
}

/// What the supervisor of a run hands on to all that the run starts.
pub fn handed_on(job: &JobDir, n: u32) -> Vec<FileId> {
    let id = |path: PathBuf| {
        let file = std::fs::metadata(path).ok()?;
        Some((u32::try_from(file.dev()).ok()?, file.ino()))
    };
    let both = [job.lock(), job.log(n)];
    both.into_iter().filter_map(id).collect()
}

/// The files that this process has open for writing. If macOS does not say,
/// there are none. An error means that nobody could be asked.
pub fn ask(program: &Path, who: &Ident) -> io::Result<Answer> {
    // One that cannot even end itself is of no more use, so there are some.
    static HELPERS: [Helper; 8] = [const { Helper::new() }; 8];
    let mut last = None;
    for helper in &HELPERS {
        let mut command = Command::new(program);
        command.arg(VERB).arg(format!("{}:{}", who.pid, who.unique));
        match helper.ask(command, PATIENCE) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => last = Some(error),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => return Ok(Answer::default()),
            Err(error) => return Err(error),
            Ok(answer) if answer.status.code().is_some_and(|code| code != 0) => {
                return Err(io::Error::other(format!("it ended with {}", answer.status)));
            }
            Ok(answer) => return Ok(understand(&answer.text, who)),
        }
    }
    Err(last.unwrap_or_else(|| io::ErrorKind::WouldBlock.into()))
}

fn understand(text: &str, who: &Ident) -> Answer {
    let mut answer = Answer::default();
    for line in text.lines() {
        if let Some((disk, file)) = line.split_once(' ')
            && let (Ok(disk), Ok(file)) = (disk.parse(), file.parse())
        {
            answer.files.push((disk, file));
        }
        answer.is_all = line == ALL;
    }
    // Asked last, so the files are not those of a later user of the number.
    if proc::is_alive(who) {
        answer
    } else {
        Answer {
            files: Vec::new(),
            is_all: true,
        }
    }
}

/// The other side of `ask`: a line for each file, as soon as it is found.
pub fn answer(args: &[String]) -> i32 {
    let [who] = args else {
        return 1;
    };
    let Some((Ok(pid), Ok(unique))) = who
        .split_once(':')
        .map(|(pid, unique)| (pid.parse(), unique.parse()))
    else {
        return 1;
    };
    sys::end_after(STUCK_SECS);
    // Otherwise it would be somebody else's.
    if proc::is_alive(&Ident { pid, unique }) {
        written_by(pid, &mut |(disk, file)| println!("{disk} {file}"));
    }
    println!("{ALL}");
    0
}

/// The files that a process has open for writing.
pub(super) fn written_by(pid: i32, tell: &mut dyn FnMut(FileId)) {
    const PROC_PIDFDVNODEINFO: i32 = 1;
    const FWRITE: u32 = 2;
    /// `struct vnode_fdinfo`
    #[repr(C)]
    struct Open {
        flags: u32,
        status: u32,
        offset: i64,
        kind: i32,
        guard: u32,
        file: libc::vnode_info,
    }
    let list = |to: *mut c_void, bytes: i32| {
        // SAFETY: the kernel writes at most the given number of bytes.
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, to, bytes) }
    };
    let count = |bytes: i32| usize::try_from(bytes).unwrap_or(0) / size_of::<libc::proc_fdinfo>();
    let none = libc::proc_fdinfo {
        proc_fd: 0,
        proc_fdtype: 0,
    };
    let mut open = vec![none; count(list(std::ptr::null_mut(), 0))];
    let bytes = i32::try_from(size_of_val(&open[..])).unwrap_or(0);
    let got = list(open.as_mut_ptr().cast(), bytes);
    open.truncate(count(got));
    for fd in &open {
        if fd.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
            continue;
        }
        let size = size_of::<Open>() as i32;
        // SAFETY: as above, and all of it may be zero.
        let (got, info) = unsafe {
            let mut info: Open = std::mem::zeroed();
            let to = (&raw mut info).cast();
            let got = libc::proc_pidfdinfo(pid, fd.proc_fd, PROC_PIDFDVNODEINFO, to, size);
            (got, info)
        };
        if got == size && info.flags & FWRITE != 0 {
            let file = info.file.vi_stat;
            tell((file.vst_dev, file.vst_ino));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use super::*;

    #[test]
    fn only_files_that_are_open_for_writing_count() {
        let folder = crate::testing::TempDir::new("open");
        let paths = ["read", "written"].map(|name| folder.path().join(name));
        let [read, written] = paths.each_ref().map(|path| {
            std::fs::write(path, "").unwrap();
            let file = std::fs::metadata(path).unwrap();
            (file.dev() as u32, file.ino())
        });
        let append = std::fs::OpenOptions::new().append(true).open(&paths[1]);
        let mut child = Command::new("/bin/sleep")
            .arg("60")
            .stdin(std::fs::File::open(&paths[0]).unwrap())
            .stdout(append.unwrap())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let who = proc::find(child.id() as i32).unwrap().ident;
        let mut files = Vec::new();
        written_by(who.pid, &mut |file| files.push(file));
        let line = format!("{} {}\n", written.0, written.1);
        let whole = understand(&format!("{line}{ALL}\n"), &who);
        let part = understand(&line, &who);
        crate::testing::end(&mut child);
        assert!(files.contains(&written) && !files.contains(&read));
        assert_eq!((whole.files, whole.is_all), (vec![written], true));
        // What was found before it got stuck counts.
        assert_eq!((part.files, part.is_all), (vec![written], false));
        // It has ended, so by now that could be somebody else.
        let gone = understand(&line, &who);
        assert_eq!((gone.files, gone.is_all), (vec![], true));
    }

    #[test]
    fn what_makes_no_sense_is_not_answered() {
        for wrong in ["", "1", "x:2", "1:y"] {
            assert_eq!(answer(&[wrong.to_owned()]), 1, "{wrong}");
        }
        assert_eq!(answer(&[]), 1);
        let own = proc::find(std::process::id() as i32).unwrap().ident;
        assert!(ask(Path::new("/no/such/program"), &own).is_err());
        // Whoever does not know the question has not said that there are none.
        assert!(ask(Path::new("/usr/bin/false"), &own).is_err());
        let silent = ask(Path::new("/usr/bin/true"), &own).unwrap();
        assert_eq!(silent, Answer::default());
    }

    #[test]
    fn one_that_never_answers_does_not_keep_others_from_being_asked() {
        let folder = crate::testing::TempDir::new("open");
        let program = |name: &str, script: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = folder.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let own = proc::find(std::process::id() as i32).unwrap().ident;
        // As if macOS did not even let it end itself.
        let hangs = program("hangs", "echo 1 2; exec /bin/sleep 6");
        assert_eq!(ask(&hangs, &own).unwrap(), Answer::default());
        let answers = program("answers", "echo 1 2; echo all");
        let answer = ask(&answers, &own).unwrap();
        assert_eq!((answer.files, answer.is_all), (vec![(1, 2)], true));
    }
}
