//! How much memory macOS lets the GPU use, for all programs together.
//!
//! Only Metal knows. Once it is loaded it cannot be got rid of again, and it
//! makes the process bigger for good. So the scheduler never loads it, but
//! has a process of its own look, which ends right after that.

use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::mem::transmute;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::helper::Helper;

/// So long may the process that loads Metal live, and so long we wait for it.
pub const PATIENCE_SECS: u32 = 20;

const METAL: &CStr = c"/System/Library/Frameworks/Metal.framework/Metal";
const OBJC: &CStr = c"/usr/lib/libobjc.A.dylib";

/// The address of a function. Its library stays loaded, so it stays valid.
fn find(library: &CStr, name: &CStr) -> io::Result<*mut c_void> {
    // SAFETY: both are valid C strings, and `dlsym` only gets a library that
    // has been opened.
    let address = unsafe {
        let library = libc::dlopen(library.as_ptr(), libc::RTLD_LAZY);
        if library.is_null() {
            library
        } else {
            libc::dlsym(library, name.as_ptr())
        }
    };
    if address.is_null() {
        let name = name.to_string_lossy();
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("this macOS has no {name}"),
        ));
    }
    Ok(address)
}

/// Ask Metal in this very process. Everybody but `gpu-limit` wants
/// [`ask_child`] instead.
pub fn read_limit_mb() -> io::Result<u64> {
    type Object = *mut c_void;
    type Name = *const c_void;
    let create = find(METAL, c"MTLCreateSystemDefaultDevice")?;
    let register = find(OBJC, c"sel_registerName")?;
    let send = find(OBJC, c"objc_msgSend")?;
    let push = find(OBJC, c"objc_autoreleasePoolPush")?;
    let pop = find(OBJC, c"objc_autoreleasePoolPop")?;
    // SAFETY: these are the types from Apple's headers. `objc_msgSend` has to
    // be called with those of the method that it leads to, hence two of them.
    // A function with "Create" in its name hands over an object that the
    // caller has to release.
    let bytes = unsafe {
        let create: extern "C" fn() -> Object = transmute(create);
        let register: extern "C" fn(*const c_char) -> Name = transmute(register);
        let ask: extern "C" fn(Object, Name) -> u64 = transmute(send);
        let tell: extern "C" fn(Object, Name) = transmute(send);
        let push: extern "C" fn() -> *mut c_void = transmute(push);
        let pop: extern "C" fn(*mut c_void) = transmute(pop);
        // For what Metal itself leaves to be released later.
        let pool = push();
        let device = create();
        let bytes = (!device.is_null()).then(|| {
            let bytes = ask(device, register(c"recommendedMaxWorkingSetSize".as_ptr()));
            tell(device, register(c"release".as_ptr()));
            bytes
        });
        pop(pool);
        bytes
    };
    match bytes {
        None => Err(io::Error::other("Metal finds no GPU")),
        Some(0) => Err(io::Error::other("Metal does not name a limit")),
        Some(bytes) => Ok(bytes >> 20),
    }
}

/// Have `program gpu-limit` ask Metal. If that hangs, it ends itself after
/// [`PATIENCE_SECS`], so nobody has to signal it.
pub fn ask_child(program: &Path) -> io::Result<u64> {
    static CHILD: Helper = Helper::new();
    let mut command = Command::new(program);
    command.arg("gpu-limit");
    let answer = CHILD.ask(command, Duration::from_secs(PATIENCE_SECS.into()))?;
    let line = answer.text.lines().next().unwrap_or("no answer");
    match line.parse() {
        Ok(mb) if answer.status.success() => Ok(mb),
        _ => Err(io::Error::other(format!("{line} ({})", answer.status))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_of_this_machine_makes_sense() {
        let total_mb = crate::mac::sys::sysctl_number("hw.memsize").unwrap() >> 20;
        let limit = read_limit_mb().unwrap();
        assert!(limit > total_mb / 4 && limit <= total_mb, "{limit} MB");
        assert_eq!(read_limit_mb().unwrap(), limit, "and can be asked again");
    }

    #[test]
    fn what_macos_does_not_have_is_an_error() {
        assert!(find(c"/no/such/library", c"anything").is_err());
        assert!(find(OBJC, c"no_such_function").is_err());
    }
}
