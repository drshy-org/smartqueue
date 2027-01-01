//! Small wrappers around system calls.

use std::ffi::{CStr, CString};
use std::io;
use std::sync::OnceLock;

/// The way to ask the kernel about the machine. Asked for only once, because
/// macOS counts how often it has been handed out.
pub fn host() -> libc::mach_port_t {
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    // SAFETY: no arguments that could be invalid.
    #[allow(deprecated)]
    *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
}

/// Read a fixed-size value from `sysctl`.
pub fn sysctl<T: Copy + Default>(name: &str) -> io::Result<T> {
    let c_name = CString::new(name).expect("sysctl names have no NUL");
    let mut value = T::default();
    let mut size = size_of::<T>();
    // SAFETY: `value` is a plain number of exactly `size` bytes.
    let rc = unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            (&raw mut value).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if size != size_of::<T>() {
        return Err(io::Error::other(format!("{name}: unexpected size {size}")));
    }
    Ok(value)
}

/// Read a whole number, whatever its size: macOS keeps some of its counters in
/// 4 bytes and others in 8, and has changed its mind before.
pub fn sysctl_number(name: &str) -> io::Result<u64> {
    let c_name = CString::new(name).expect("sysctl names have no NUL");
    let mut buffer = [0u8; 8];
    let mut size = buffer.len();
    // SAFETY: the kernel writes at most `size` bytes into `buffer`.
    let rc = unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    match (rc, size) {
        (0, 4) => Ok(u64::from(u32::from_ne_bytes([
            buffer[0], buffer[1], buffer[2], buffer[3],
        ]))),
        (0, 8) => Ok(u64::from_ne_bytes(buffer)),
        (0, _) => Err(io::Error::other(format!("{name}: unexpected size {size}"))),
        _ => Err(io::Error::last_os_error()),
    }
}

pub fn sysctl_string(name: &str) -> io::Result<String> {
    let c_name = CString::new(name).expect("sysctl names have no NUL");
    let mut buffer = [0u8; 256];
    let mut size = buffer.len();
    // SAFETY: the kernel writes at most `size` bytes into `buffer`.
    let rc = unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let text = CStr::from_bytes_until_nul(&buffer[..size]).map_err(io::Error::other)?;
    Ok(text.to_string_lossy().into_owned())
}

static PRETENDED: OnceLock<String> = OnceLock::new();

/// Another value for every start of the machine.
pub fn boot_id() -> io::Result<String> {
    match PRETENDED.get() {
        Some(id) => Ok(id.clone()),
        None => sysctl_string("kern.bootsessionuuid"),
    }
}

/// Only for the program that tests what happens after a restart of the
/// machine. The program that people use never calls this.
pub fn pretend_boot_id(id: &str) {
    let _ = PRETENDED.set(id.to_owned());
}

/// Which build of macOS this is. It changes with every update, also with those
/// that keep the version number.
pub fn os_build() -> io::Result<String> {
    sysctl_string("kern.osversion")
}

/// Allow enough open files for many waiting clients. Jobs inherit the limit.
pub fn raise_open_files(wanted: u64) -> io::Result<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: plain struct in, plain struct out.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if limit.rlim_cur < wanted {
        limit.rlim_cur = wanted.min(limit.rlim_max);
        // SAFETY: as above.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(limit.rlim_cur)
}

pub fn user_id() -> u32 {
    // SAFETY: cannot fail.
    unsafe { libc::getuid() }
}

/// The home folder that belongs to the account, whatever `HOME` says.
pub fn user_home() -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = [0u8; 4096];
    let mut found = std::ptr::null_mut();
    // SAFETY: all pointers are valid, and the length is that of the buffer.
    let failed = unsafe {
        libc::getpwuid_r(
            user_id(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &raw mut found,
        )
    };
    if failed != 0 || found.is_null() {
        return None;
    }
    // SAFETY: found, so its fields point to strings in `buffer`.
    let path = unsafe { std::ffi::CStr::from_ptr((*found).pw_dir) };
    Some(std::ffi::OsString::from_vec(path.to_bytes().to_vec()).into())
}

pub fn random_id() -> String {
    let mut bytes = [0u8; 16];
    // SAFETY: fills exactly the given buffer and cannot fail.
    unsafe { libc::arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len()) };
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A signal set holding exactly the given signals.
pub fn signal_set(signals: &[i32]) -> libc::sigset_t {
    // SAFETY: `sigemptyset` initialises the set before it is used.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        for &signal in signals {
            libc::sigaddset(&raw mut set, signal);
        }
        set
    }
}

/// Block signals in this thread and every thread it starts from now on.
pub fn block_signals(signals: &[i32]) {
    let set = signal_set(signals);
    // SAFETY: valid set, old mask not wanted.
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut()) };
}

/// macOS throws `SIGCHLD` away, even while it is blocked, unless somebody has
/// said what to do with it. After this it can be waited for.
pub fn keep_child_signals() {
    extern "C" fn nothing(_: i32) {}
    let handler: extern "C" fn(i32) = nothing;
    // SAFETY: the handler does nothing, so it may run at any time.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&raw mut action.sa_mask);
        libc::sigaction(libc::SIGCHLD, &raw const action, std::ptr::null_mut());
    }
}

/// Let macOS end this very process after so many seconds, wherever it hangs by
/// then. So nobody else has to signal it, and nobody can hit a wrong one.
pub fn end_after(seconds: u32) {
    let set = signal_set(&[libc::SIGALRM]);
    // SAFETY: valid set, old mask not wanted, and we do not use this signal
    // for anything else.
    unsafe {
        // Whoever has started us may have ignored or blocked it. A new
        // process inherits both.
        libc::signal(libc::SIGALRM, libc::SIG_DFL);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const set, std::ptr::null_mut());
        libc::alarm(seconds);
    }
}

/// Close whatever was open when this process was started, apart from the first
/// three. If two are started at the same moment, one can get what is meant for
/// the other. Only for the very beginning, when nothing else is open yet.
pub fn close_what_was_handed_down() {
    let Ok(open) = std::fs::read_dir("/dev/fd") else {
        return;
    };
    let number = |entry: io::Result<std::fs::DirEntry>| {
        let name = entry.ok()?.file_name();
        name.to_str()?.parse::<i32>().ok()
    };
    let all: Vec<i32> = open.filter_map(number).collect();
    for file in all.into_iter().filter(|&file| file > 2) {
        // SAFETY: nothing in this process has opened any of these. One was the
        // folder, and closing that again does nothing.
        unsafe { libc::close(file) };
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Command;

    use super::*;

    #[test]
    fn the_build_is_the_one_that_macos_names() {
        let named = Command::new("/usr/bin/sw_vers")
            .arg("-buildVersion")
            .output()
            .unwrap();
        let named = String::from_utf8(named.stdout).unwrap();
        assert_eq!(os_build().unwrap(), named.trim());
    }

    #[test]
    fn a_process_that_hangs_ends_itself() {
        let mut command = Command::new("/bin/sleep");
        command.arg("10");
        // SAFETY: only system calls that are allowed between `fork` and
        // `exec`. The alarm stays set when the program is loaded.
        unsafe {
            command.pre_exec(|| {
                block_signals(&[libc::SIGALRM]);
                end_after(1);
                Ok(())
            })
        };
        let status = command.status().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGALRM));
    }
}
