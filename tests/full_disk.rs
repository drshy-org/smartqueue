//! The disk is full, except for what has been set aside for the ledger. That is
//! only pretended: three calls of the system are answered here instead.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_int};
use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use smartqueue::core::model::{Level, Line, State};
use smartqueue::core::rules::Rules;
use smartqueue::core::shares::Shares;
use smartqueue::daemon::open_socket;
use smartqueue::files::Spec;
use smartqueue::mac::{disk, sys};
use smartqueue::paths::Home;
use smartqueue::ports::{NewJob, Store, StoreError, Submitted};
use smartqueue::rebuild::{Present, rebuild};
use smartqueue::sqlite::SqliteStore;

thread_local! {
    static PRETEND: Cell<bool> = const { Cell::new(false) };
}

/// Full, for as long as nobody has deleted what was set aside in that folder.
fn is_full(folder: &CStr) -> bool {
    PRETEND.get() && {
        let folder = PathBuf::from(folder.to_str().unwrap());
        folder.ancestors().any(|f| f.join("spare").exists())
    }
}

/// How much room there is.
///
/// # Safety
/// As for the real one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn statfs(path: *const c_char, info: *mut libc::statfs) -> c_int {
    unsafe {
        let fd = libc::open(path, libc::O_RDONLY);
        if fd < 0 {
            return -1;
        }
        let done = libc::fstatfs(fd, info);
        libc::close(fd);
        if is_full(CStr::from_ptr(path)) {
            (*info).f_bavail = 0;
        }
        done
    }
}

/// The last step of whoever writes a file. On a disk that is really full it
/// would fail a little earlier.
///
/// # Safety
/// As for the real one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rename(from: *const c_char, to: *const c_char) -> c_int {
    unsafe {
        let own = CStr::from_ptr(to).to_str().unwrap().contains("/jobs/");
        if own && is_full(CStr::from_ptr(to)) {
            *libc::__error() = libc::ENOSPC;
            return -1;
        }
        libc::renameat(libc::AT_FDCWD, from, libc::AT_FDCWD, to)
    }
}

/// A socket is a file as well, and a new one.
///
/// # Safety
/// As for the real one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bind(
    socket: c_int,
    address: *const libc::sockaddr,
    length: libc::socklen_t,
) -> c_int {
    type Bind = unsafe extern "C" fn(c_int, *const libc::sockaddr, libc::socklen_t) -> c_int;
    unsafe {
        let path = (*address.cast::<libc::sockaddr_un>()).sun_path.as_ptr();
        if is_full(CStr::from_ptr(path)) {
            *libc::__error() = libc::ENOSPC;
            return -1;
        }
        let real = libc::dlsym(libc::RTLD_NEXT, c"bind".as_ptr());
        assert!(!real.is_null());
        std::mem::transmute::<*mut libc::c_void, Bind>(real)(socket, address, length)
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("sq-{tag}-{}", &sys::random_id()[..6]));
        fs::create_dir_all(path.join("jobs")).unwrap();
        Folder(path)
    }

    fn home(&self) -> Home {
        Home::new(self.0.clone())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn spec(job: i64) -> Spec {
    Spec {
        ledger_id: "ledger".into(),
        job,
        request_id: format!("r{job}"),
        command: vec!["work".into()],
        cwd: "/tmp".into(),
        need_mb: 1,
        stop_mb: None,
        remind_secs: None,
        level: Level::Normal,
        can_stop: true,
        uses_gpu: false,
        shares: Some(Shares::new()),
        kind: None,
        submitted_by: "tests".into(),
        submitted_at: 1,
    }
}

fn new_job() -> NewJob {
    NewJob {
        request_id: "r1".into(),
        command: vec!["work".into()],
        cwd: "/tmp".into(),
        need_mb: 1,
        stop_mb: None,
        remind_secs: None,
        level: Level::Normal,
        can_stop: true,
        uses_gpu: false,
        shares: Shares::new(),
        sent_shares: Shares::new(),
        kind: None,
        submitted_by: "tests".into(),
        line: Line::default(),
    }
}

#[test]
fn an_accepted_job_has_its_files_even_if_the_disk_was_full() {
    let folder = Folder::new("full-submit");
    let home = folder.home();
    let mut store = SqliteStore::open(&home, false).unwrap();
    fs::write(home.spare(), "room").unwrap();
    PRETEND.set(true);
    let there = home.clone();
    let accepted = store.submit(
        &new_job(),
        1,
        Box::new(move |id| {
            fs::create_dir_all(there.job(id).root())?;
            disk::replace(&there.job(id).spec(), &disk::to_json(&spec(id))?)
        }),
    );
    PRETEND.set(false);
    // To say that it cannot be saved is fine as well.
    match accepted {
        Err(StoreError::CannotSave(_)) => {}
        Err(other) => panic!("{other}"),
        Ok(Submitted::Known(_)) => panic!("known already"),
        Ok(Submitted::New(job)) => assert!(
            home.job(job.id).spec().exists(),
            "job {} is in the ledger as {:?}, but none of its files has been written",
            job.id,
            job.state
        ),
    }
}

#[test]
fn a_ledger_can_be_put_together_again_with_the_room_set_aside_for_it() {
    let folder = Folder::new("full-rebuild");
    let home = folder.home();
    fs::create_dir(home.job(1).root()).unwrap();
    disk::replace(&home.job(1).spec(), &disk::to_json(&spec(1)).unwrap()).unwrap();
    fs::write(home.spare(), "room").unwrap();
    fs::write(home.ledger(), "nonsense").unwrap();
    let boot_id = sys::boot_id().unwrap();
    let rules = Rules::for_machine(65_536, 1_000_000);
    let present = Present {
        boot_id: &boot_id,
        os_build: "A",
        rules: &rules,
    };
    PRETEND.set(true);
    let mut said = Vec::new();
    // launchd starts it again and again.
    for _ in 0..3 {
        let made = match SqliteStore::open(&home, true) {
            Ok(store) => Ok(store),
            Err(why @ (StoreError::Broken(_) | StoreError::Lost)) => rebuild(&home, &why, &present),
            Err(other) => Err(other),
        };
        match made {
            Ok(store) => {
                PRETEND.set(false);
                let state = store.entry(1).unwrap().unwrap().job.state;
                return assert_eq!(state, State::Interrupted);
            }
            Err(error) => said.push(error.to_string()),
        }
    }
    PRETEND.set(false);
    panic!(
        "the room is still set aside: {}, and there is no ledger: {said:?}",
        home.spare().exists()
    );
}

/// Without its socket the scheduler can only end, and nobody hears why.
#[test]
fn the_scheduler_can_be_asked_even_if_the_disk_is_full() {
    let folder = Folder::new("full-socket");
    let home = folder.home();
    fs::write(home.spare(), "room").unwrap();
    PRETEND.set(true);
    let socket = open_socket(&home);
    PRETEND.set(false);
    let listener = socket.expect("what was set aside is enough for this");
    let asks = UnixStream::connect(home.socket());
    assert!(asks.is_ok() && listener.accept().is_ok());
}
