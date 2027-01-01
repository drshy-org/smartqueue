//! Starting processes with `posix_spawn`.
//!
//! Every descriptor that is not named here is closed in the new process, so
//! neither a supervisor nor a job can end up holding the ledger, the socket or
//! the scheduler's lock.

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::sys::signal_set;

const POSIX_SPAWN_SETPGROUP: libc::c_short = 0x0002;
const POSIX_SPAWN_SETSIGDEF: libc::c_short = 0x0004;
const POSIX_SPAWN_SETSIGMASK: libc::c_short = 0x0008;
const POSIX_SPAWN_SETSID: libc::c_short = 0x0400;
const POSIX_SPAWN_CLOEXEC_DEFAULT: libc::c_short = 0x4000;

unsafe extern "C" {
    fn posix_spawn_file_actions_addinherit_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        fd: libc::c_int,
    ) -> libc::c_int;
    fn posix_spawn_file_actions_addchdir_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        path: *const libc::c_char,
    ) -> libc::c_int;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Leader of a new session, out of reach of whatever happens to ours.
    OwnSession,
    /// Same session, but a group of its own.
    OwnGroup,
}

pub struct Spawn<'a> {
    pub program: &'a Path,
    /// Including the program's own name as the first one.
    pub args: &'a [OsString],
    pub env: &'a [(OsString, OsString)],
    pub cwd: &'a Path,
    pub place: Place,
    /// Signals that stay blocked until the new process is ready for them.
    pub blocked: &'a [i32],
    /// Where standard output and error go; `None` is the null device.
    pub output: Option<RawFd>,
    /// Other descriptors that the new process shall keep.
    pub keep: &'a [RawFd],
}

fn c_string(text: &OsStr) -> io::Result<CString> {
    CString::new(text.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "text contains a NUL byte"))
}

fn check(rc: libc::c_int) -> io::Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(rc))
    }
}

struct Actions(libc::posix_spawn_file_actions_t);
impl Drop for Actions {
    fn drop(&mut self) {
        // SAFETY: initialised in `spawn`.
        unsafe { libc::posix_spawn_file_actions_destroy(&raw mut self.0) };
    }
}
struct Attributes(libc::posix_spawnattr_t);
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialised in `spawn`.
        unsafe { libc::posix_spawnattr_destroy(&raw mut self.0) };
    }
}

/// Whether the machine has no room for another process at the moment. Then it
/// is not the fault of what was to be started.
pub fn is_crowded(error: &io::Error) -> bool {
    let codes = [libc::EAGAIN, libc::ENOMEM, libc::EMFILE, libc::ENFILE];
    error
        .raw_os_error()
        .is_some_and(|code| codes.contains(&code))
}

/// Returns the process number. Errors such as "not found" are reported here
/// and leave no process behind.
pub fn spawn(what: &Spawn<'_>) -> io::Result<i32> {
    let program = c_string(what.program.as_os_str())?;
    let cwd = c_string(what.cwd.as_os_str())?;
    let args = what
        .args
        .iter()
        .map(|a| c_string(a))
        .collect::<io::Result<Vec<_>>>()?;
    let env = what
        .env
        .iter()
        .map(|(key, value)| {
            let mut entry = key.clone();
            entry.push("=");
            entry.push(value);
            c_string(&entry)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let pointers = |list: &[CString]| {
        list.iter()
            .map(|s| s.as_ptr().cast_mut())
            .chain(std::iter::once(std::ptr::null_mut()))
            .collect::<Vec<*mut libc::c_char>>()
    };
    let (arg_list, env_list) = (pointers(&args), pointers(&env));

    // SAFETY: every pointer passed below points to a value that lives until
    // the end of this block, and both lists end with a null pointer.
    unsafe {
        let mut raw = std::mem::zeroed();
        check(libc::posix_spawn_file_actions_init(&raw mut raw))?;
        let mut actions = Actions(raw);
        let actions = &raw mut actions.0;
        check(libc::posix_spawn_file_actions_addopen(
            actions,
            0,
            c"/dev/null".as_ptr(),
            libc::O_RDONLY,
            0,
        ))?;
        for fd in [1, 2] {
            check(match what.output {
                Some(output) => libc::posix_spawn_file_actions_adddup2(actions, output, fd),
                None => libc::posix_spawn_file_actions_addopen(
                    actions,
                    fd,
                    c"/dev/null".as_ptr(),
                    libc::O_WRONLY,
                    0,
                ),
            })?;
        }
        for &fd in what.keep {
            check(posix_spawn_file_actions_addinherit_np(actions, fd))?;
        }
        check(posix_spawn_file_actions_addchdir_np(actions, cwd.as_ptr()))?;

        let mut raw = std::mem::zeroed();
        check(libc::posix_spawnattr_init(&raw mut raw))?;
        let mut attributes = Attributes(raw);
        let attributes = &raw mut attributes.0;
        let place = match what.place {
            Place::OwnSession => POSIX_SPAWN_SETSID,
            Place::OwnGroup => POSIX_SPAWN_SETPGROUP,
        };
        check(libc::posix_spawnattr_setpgroup(attributes, 0))?;
        let mask = signal_set(what.blocked);
        check(libc::posix_spawnattr_setsigmask(
            attributes,
            &raw const mask,
        ))?;
        let mut every: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&raw mut every);
        check(libc::posix_spawnattr_setsigdefault(
            attributes,
            &raw const every,
        ))?;
        check(libc::posix_spawnattr_setflags(
            attributes,
            place | POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_CLOEXEC_DEFAULT,
        ))?;

        let mut pid = 0;
        check(libc::posix_spawn(
            &raw mut pid,
            program.as_ptr(),
            actions,
            attributes,
            arg_list.as_ptr(),
            env_list.as_ptr(),
        ))?;
        Ok(pid)
    }
}

/// Find a command the way a shell does, using the `PATH` it will run with.
pub fn find_program(
    command: &OsStr,
    cwd: &Path,
    path: Option<&OsStr>,
) -> io::Result<std::path::PathBuf> {
    let not_found = || {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("command not found: {}", command.to_string_lossy()),
        )
    };
    if command.is_empty() {
        return Err(not_found());
    }
    if command.as_bytes().contains(&b'/') {
        let full = cwd.join(command);
        return if full.exists() {
            Ok(full)
        } else {
            Err(not_found())
        };
    }
    let default = OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin");
    let mut denied = false;
    for folder in std::env::split_paths(path.unwrap_or(default)) {
        let full = cwd.join(folder).join(command);
        let Ok(c_full) = c_string(full.as_os_str()) else {
            continue;
        };
        if !full.is_file() {
            continue;
        }
        // SAFETY: valid path.
        if unsafe { libc::access(c_full.as_ptr(), libc::X_OK) } == 0 {
            return Ok(full);
        }
        denied = true;
    }
    if denied {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("not allowed to run: {}", command.to_string_lossy()),
        ))
    } else {
        Err(not_found())
    }
}
