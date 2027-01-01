//! `uninstall` as people run it, in a made-up home
//! folder. Nothing is ever registered with launchd here: it is only asked
//! about names of tests, which it does not know.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use smartqueue::core::model::{Level, Line, State};
use smartqueue::core::shares::Shares;
use smartqueue::core::state;
use smartqueue::mac::sys;
use smartqueue::paths::Home;
use smartqueue::ports::{Entry, NewJob, Store, Submitted};
use smartqueue::sqlite::SqliteStore;

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

struct User {
    root: PathBuf,
    /// Where the scheduler keeps everything.
    home: PathBuf,
    /// What launchd would call it.
    label: String,
}

impl Drop for User {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl User {
    fn new(folder: &str) -> Self {
        let root = std::env::temp_dir().join(format!("sq-user-{}", &sys::random_id()[..8]));
        fs::create_dir_all(root.join("Library/LaunchAgents")).unwrap();
        let home = root.join(folder);
        fs::create_dir_all(&home).unwrap();
        let label = format!("smartqueue.test.{}", &sys::random_id()[..8]);
        User { root, home, label }
    }

    /// As after some jobs that have all ended.
    fn used(&self) {
        drop(SqliteStore::open(&Home::new(self.home.clone()), false).unwrap());
        for name in [
            "config.toml",
            "config.applied.toml",
            "scheduler.lock",
            "spare",
            "smartqueue",
            // An update was cut off.
            "smartqueue.before",
            "smartqueue.tmp.77.0",
        ] {
            fs::write(self.home.join(name), "").unwrap();
        }
        fs::create_dir_all(self.home.join("logs")).unwrap();
        fs::create_dir_all(self.home.join("jobs/1")).unwrap();
        fs::write(self.home.join("logs/scheduler.log"), "x").unwrap();
        fs::write(self.home.join("jobs/1/spec.json"), "{}").unwrap();
        fs::write(self.home.join("jobs/1/attempt-1.log"), "precious").unwrap();
    }

    fn with_a_job(&self) {
        let mut store = SqliteStore::open(&Home::new(self.home.clone()), true).unwrap();
        let new = NewJob {
            request_id: "x".into(),
            command: vec!["echo".into(), "a\nb".into()],
            cwd: "/tmp".into(),
            need_mb: 10,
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
        };
        let Submitted::New(mut job) = store.submit(&new, 1, Box::new(|_| Ok(()))).unwrap() else {
            panic!("nobody has submitted it before");
        };
        state::end_waiting(&mut job, State::Cancelled, "not needed".into(), 2).unwrap();
        store.save(&Entry { job, attempt: None }, None, 2).unwrap();
    }

    fn uninstall(&self, options: &[&str]) -> (i32, String) {
        let done = Command::new(env!("CARGO_BIN_EXE_smartqueue"))
            .arg("uninstall")
            .args(options)
            .env("HOME", &self.root)
            .env("SMARTQUEUE_HOME", &self.home)
            .env("SMARTQUEUE_LABEL", &self.label)
            .current_dir(&self.root)
            .output()
            .unwrap();
        let said = [done.stdout, done.stderr].concat();
        let said = String::from_utf8(said).unwrap();
        eprintln!("uninstall {options:?}: {:?}\n{said}", done.status.code());
        (done.status.code().unwrap(), said)
    }
}

impl User {
    /// Installed with a command that somebody has put into this folder.
    fn with_command(&self, folder: &str) -> PathBuf {
        let folder = self.root.join(folder);
        fs::create_dir_all(&folder).unwrap();
        let command = folder.join("smartqueue");
        for path in [&command, &self.home.join("smartqueue")] {
            fs::write(path, "the program").unwrap();
        }
        let home = Home::new(self.home.clone());
        smartqueue::command::remember(&home, &command, &[folder]).unwrap();
        command
    }

    /// What launchd reads, for the scheduler with this folder. It is never told
    /// to do so.
    fn registered_for(&self, folder: &Path) -> PathBuf {
        let name = format!("Library/LaunchAgents/{}.plist", self.label);
        let text = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{}</string>\n\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>SMARTQUEUE_HOME</key>\n\t\t<string>{}</string>\n\t</dict>\n</dict>\n</plist>\n",
            self.label,
            folder.display()
        );
        let plist = self.root.join(name);
        fs::write(&plist, text).unwrap();
        plist
    }
}

fn left(folder: &Path) -> Vec<String> {
    let items = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut names: Vec<String> = items
        .map(|item| item.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn files_of_somebody_else_in_a_badly_chosen_folder_stay() {
    // The queue has never been in this folder.
    let user = User::new("Documents");
    fs::write(user.home.join("ledger.xlsx"), "the books of ten years").unwrap();
    fs::write(user.home.join("config.toml"), "title = \"my project\"").unwrap();
    fs::create_dir(user.home.join("logs")).unwrap();
    fs::write(user.home.join("logs/diary.txt"), "mine").unwrap();
    let before = left(&user.home);
    user.uninstall(&["--yes"]);
    assert_eq!(left(&user.home), before);
}

#[test]
fn a_file_that_finder_has_left_does_not_get_in_the_way() {
    let user = User::new("home");
    user.used();
    fs::write(user.home.join("jobs/.DS_Store"), "x").unwrap();
    fs::write(user.home.join("config.toml"), "# my own settings").unwrap();
    let (code, said) = user.uninstall(&["--keep-logs", "--yes"]);
    assert_eq!(code, 0, "{said}\nleft: {:?}", left(&user.home));
    assert!(user.home.join("jobs/1/attempt-1.log").exists());
}

#[test]
fn the_output_that_was_kept_can_be_removed_later() {
    let user = User::new("home");
    user.used();
    assert_eq!(user.uninstall(&["--keep-logs", "--yes"]).0, 0);
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert!(!user.home.exists(), "{:?}", left(&user.home));
}

/// The ledger is gone, and somebody wants to know what the output is of.
#[test]
fn it_is_written_down_what_was_kept() {
    let user = User::new("home");
    user.used();
    user.with_a_job();
    // Whatever was kept before.
    let list = user.home.join("logs/kept-jobs.jsonl");
    fs::write(&list, "from an earlier time\n").unwrap();
    assert_eq!(user.uninstall(&["--keep-logs", "--yes"]).0, 0);
    let text = fs::read_to_string(&list).unwrap();
    let (first, job) = text.trim_end().split_once('\n').unwrap();
    assert_eq!(first, "from an earlier time");
    let job: serde_json::Value = serde_json::from_str(job).unwrap();
    assert_eq!(job["job"], 2);
    assert_eq!(job["state"], "cancelled");
    assert_eq!(job["command"], serde_json::json!(["echo", "a\nb"]));
    assert_eq!(mode(&list), 0o600);
    assert_eq!(user.uninstall(&["--yes"]).0, 0);
    assert!(!user.home.exists(), "{:?}", left(&user.home));
}

/// The output is more important than the list of it.
#[test]
fn if_that_is_not_possible_the_rest_is_removed_all_the_same() {
    let user = User::new("home");
    user.used();
    user.with_a_job();
    let logs = user.home.join("logs");
    fs::remove_dir_all(&logs).unwrap();
    std::os::unix::fs::symlink("/nowhere/at/all", &logs).unwrap();
    let (code, said) = user.uninstall(&["--keep-logs", "--yes"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("there will be no list of the jobs"), "{said}");
    assert!(user.home.join("jobs/1/attempt-1.log").exists());
    assert!(!user.home.join("ledger.db").exists());
}

#[test]
fn it_leaves_nothing_of_its_own() {
    // What a scheduler leaves that could not even begin.
    let user = User::new("home");
    smartqueue::folder::put_sign(&Home::new(user.home.clone())).unwrap();
    fs::create_dir(user.home.join("logs")).unwrap();
    fs::create_dir(user.home.join("jobs")).unwrap();
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert!(!user.home.exists(), "{:?}", left(&user.home));
}

/// The folder in which it was may be full of other things.
#[test]
fn the_command_goes_as_well_and_what_is_next_to_it_stays() {
    for options in [&["--yes"][..], &["--keep-logs", "--yes"]] {
        let user = User::new("home");
        user.used();
        let command = user.with_command("bin");
        fs::write(user.root.join("bin/other"), "mine").unwrap();
        let (code, said) = user.uninstall(&options[..options.len() - 1]);
        assert!(code == 1 && command.exists(), "not without being told to");
        let name = fs::canonicalize(&command).unwrap().display().to_string();
        assert!(said.contains(&name), "it is announced: {said}");
        let (code, said) = user.uninstall(options);
        assert_eq!(code, 0, "{said}");
        assert!(!command.exists(), "{said}");
        assert_eq!(left(&user.root.join("bin")), ["other"]);
        assert_eq!(user.home.exists(), options.len() == 2);
        assert!(!user.home.join("command.json").exists());
        assert!(!said.contains("not ours"), "{said}");
    }
}

#[test]
fn a_command_that_is_not_proven_to_be_ours_stays_and_is_named() {
    let user = User::new("home");
    user.used();
    let command = user.with_command("bin");
    fs::write(&command, "something else").unwrap();
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert!(command.exists() && !user.home.exists());
    let name = fs::canonicalize(&command).unwrap().display().to_string();
    let stays = format!("this stays, because it is not the version that is installed: {name}");
    assert!(said.contains(&stays), "{said}");
}

/// Both are started with the same command, and only one of them goes.
#[test]
fn the_command_stays_as_long_as_another_scheduler_needs_it() {
    let user = User::new("second");
    user.used();
    let command = user.with_command("bin");
    let other = user
        .root
        .join("Library/LaunchAgents/smartqueue.scheduler.plist");
    fs::write(&other, "x").unwrap();
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert!(command.exists() && other.exists(), "{said}");
    assert!(said.contains("may need it"), "{said}");
}

/// Everything else has to be gone first: until then somebody may need it to try
/// it once more.
#[test]
fn the_command_stays_if_something_else_cannot_be_removed() {
    use std::os::unix::fs::PermissionsExt;
    let user = User::new("home");
    user.used();
    smartqueue::folder::put_sign(&Home::new(user.home.clone())).unwrap();
    let command = user.with_command("bin");
    let logs = user.home.join("logs");
    let mode = |mode| fs::set_permissions(&logs, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o500);
    let (code, said) = user.uninstall(&["--yes"]);
    mode(0o700);
    assert!(code == 1 && command.exists(), "{said}");
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert!(!command.exists() && !user.home.exists(), "{said}");
}

/// A folder of somebody else, with a file that is called like ours.
#[test]
fn a_note_in_a_folder_that_is_not_ours_proves_nothing() {
    let user = User::new("Documents");
    let command = user.with_command("bin");
    let plist = user.registered_for(&user.home);
    let (code, said) = user.uninstall(&["--yes"]);
    assert!(code == 0 && !plist.exists(), "{said}");
    assert!(
        command.exists() && !said.contains("/bin/smartqueue"),
        "{said}"
    );
    assert!(user.home.join("command.json").exists());
}

/// Then launchd would go on starting a program that is not there any more.
#[test]
fn if_launchd_cannot_be_told_nothing_is_removed() {
    use std::os::unix::fs::PermissionsExt;
    let user = User::new("home");
    user.used();
    let command = user.with_command("bin");
    let plist = user.registered_for(&user.home);
    // What a `setup` has left that was cut off.
    let half = plist.with_extension("plist.tmp.77.0");
    fs::write(&half, "x").unwrap();
    // Copies that somebody keeps.
    let mut others = ["new.2", "tmp.2026.12.26", "tmp.mine"]
        .map(|name| plist.with_extension(format!("plist.{name}")));
    others.sort();
    for other in &others {
        fs::write(other, "x").unwrap();
    }
    let before = files_in(&user.root);
    let agents = plist.parent().unwrap();
    let mode = |mode| fs::set_permissions(agents, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o500);
    let (code, said) = user.uninstall(&["--yes"]);
    mode(0o700);
    assert!(
        code == 1 && said.contains(plist.to_str().unwrap()),
        "{said}"
    );
    assert_eq!(files_in(&user.root), before);
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert_eq!(files_in(&user.root), others);
    assert!(!command.exists());
}

/// Something else could not be removed, so everything goes on as before.
#[test]
fn what_launchd_reads_is_there_again_if_it_fails_later() {
    use std::os::unix::fs::PermissionsExt;
    let user = User::new("home");
    user.used();
    let plist = user.registered_for(&user.home);
    let text = fs::read(&plist).unwrap();
    let logs = user.home.join("logs");
    let mode = |mode| fs::set_permissions(&logs, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o500);
    let (code, said) = user.uninstall(&["--yes"]);
    mode(0o700);
    assert_eq!(code, 1, "{said}");
    assert_eq!(fs::read(&plist).ok(), Some(text), "{said}");
    assert!(user.home.join("smartqueue").exists());
}

/// As in the Finder: "Locked". Then not even its owner can delete it.
fn lock(path: &Path, flag: &str) {
    let mut chflags = Command::new("/usr/bin/chflags");
    assert!(chflags.arg(flag).arg(path).status().unwrap().success());
}

/// The last steps are the ones after which nothing of ours is there to help.
#[test]
fn whatever_cannot_be_removed_in_the_end_can_be_tried_again() {
    for locked in ["the command", "our own copy", "the note"] {
        let user = User::new("home");
        user.used();
        smartqueue::folder::put_sign(&Home::new(user.home.clone())).unwrap();
        let command = user.with_command("bin");
        let plist = user.registered_for(&user.home);
        let own = user.home.join("smartqueue");
        let note = user.home.join("command.json");
        let path = match locked {
            "the command" => &command,
            "our own copy" => &own,
            _ => &note,
        };
        lock(path, "uchg");
        let (code, said) = user.uninstall(&["--yes"]);
        lock(path, "nouchg");
        let name = fs::canonicalize(path).unwrap();
        assert!(code == 1 && said.contains("nearly everything"), "{said}");
        assert!(
            said.contains(name.file_name().unwrap().to_str().unwrap()),
            "{said}"
        );
        // Nothing may start what is only half there.
        assert!(!plist.exists(), "{locked}: {said}");
        assert_eq!(command.exists(), locked == "the command", "{locked}");
        assert_eq!(own.exists(), locked != "the note", "{locked}");
        assert!(note.exists() && user.home.join(".smartqueue").exists());
        let (code, said) = user.uninstall(&["--yes"]);
        assert_eq!(code, 0, "{locked}: {said}");
        assert!(!command.exists() && !user.home.exists(), "{locked}: {said}");
    }
}

/// Somebody has started one by hand. It is not touched, and neither is what
/// launchd reads, not even for a moment.
#[test]
fn nothing_is_removed_while_a_scheduler_runs() {
    use std::os::unix::fs::MetadataExt;
    let user = User::new("home");
    user.used();
    let command = user.with_command("bin");
    let plist = user.registered_for(&user.home);
    let file = fs::metadata(&plist).unwrap().ino();
    let before = files_in(&user.root);
    let held = smartqueue::mac::lock::open(&user.home.join("scheduler.lock")).unwrap();
    assert!(smartqueue::mac::lock::try_lock(&held).unwrap());
    let (code, said) = user.uninstall(&["--yes"]);
    assert!(code == 1 && said.contains("still runs"), "{said}");
    assert_eq!(files_in(&user.root), before);
    assert_eq!(fs::metadata(&plist).unwrap().ino(), file);
    assert!(command.exists());
}

/// Another program has started it, and still needs it.
#[test]
fn a_command_that_runs_stays() {
    let user = User::new("home");
    user.used();
    let command = user.with_command("bin");
    let program = env!("CARGO_BIN_EXE_smartqueue");
    for path in [&command, &user.home.join("smartqueue")] {
        fs::copy(program, path).unwrap();
    }
    let mut running = Command::new(&command)
        .arg("mcp")
        .env("SMARTQUEUE_HOME", &user.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let (code, said) = user.uninstall(&["--yes"]);
    // It ends when nobody asks any more.
    drop(running.stdin.take());
    running.wait().unwrap();
    assert_eq!(code, 0, "{said}");
    let reason = format!("process {} runs from it", running.id());
    assert!(command.exists() && said.contains(&reason), "{said}");
}

/// Installed before that was written down.
#[test]
fn it_says_so_if_nobody_knows_where_the_command_is() {
    let user = User::new("home");
    user.used();
    let (code, said) = user.uninstall(&["--yes"]);
    assert!(code == 0 && said.contains("nothing says where"), "{said}");
}

/// Somebody has entered it there by hand, and has to take it out by hand.
#[test]
fn the_settings_of_other_programs_are_not_touched_but_mentioned() {
    let user = User::new("home");
    user.used();
    let file = user.root.join(".other.json");
    let text = r#"{"mcpServers": {"smartqueue": {"command": "/opt/program", "args": ["mcp"]}}}"#;
    fs::write(&file, text).unwrap();
    let before = fs::metadata(&file).unwrap().modified().unwrap();
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert_eq!(fs::read_to_string(&file).unwrap(), text);
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), before);
    assert!(
        said.contains("settings of another program yourself"),
        "{said}"
    );
}

/// Not a fault: that these tests work at all.
#[test]
fn the_usual_case_works() {
    let user = User::new("home");
    user.used();
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert!(!user.home.exists(), "{:?}", left(&user.home));
}

#[test]
fn nor_does_it_matter_that_somebody_has_looked_at_what_was_kept() {
    let user = User::new("home");
    user.used();
    assert_eq!(user.uninstall(&["--keep-logs", "--yes"]).0, 0);
    // The Finder leaves this wherever somebody has looked.
    fs::write(user.home.join("jobs/1/.DS_Store"), "x").unwrap();
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert!(!user.home.exists(), "{:?}", left(&user.home));
}

/// Everything is kept on another disk, and a link leads there.
#[test]
fn a_folder_that_is_a_link_does_not_stop_it_half_way() {
    let mut user = User::new("other-disk");
    user.used();
    let link = user.root.join("home");
    std::os::unix::fs::symlink(&user.home, &link).unwrap();
    let real = std::mem::replace(&mut user.home, link);
    let (code, said) = user.uninstall(&["--yes"]);
    // Either nothing is touched, or it is brought to its end.
    let is_whole = real.join("ledger.db").exists() && real.join("jobs/1").exists();
    assert!(
        is_whole || code == 0,
        "everything is deleted, and yet it ends with {code} and would register the scheduler again: {said}"
    );
}

/// All files below this folder, wherever they are.
fn files_in(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for item in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = item.path();
        if path.is_dir() && !path.is_symlink() {
            found.extend(files_in(&path));
        } else {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// Whoever keeps the output wants to look at it.
#[test]
fn output_that_somebody_has_looked_at_can_still_be_removed() {
    let mut failed = Vec::new();
    // What somebody has made of it is theirs, so it is left and named.
    for (what, name, stays) in [
        ("opened in the Finder", ".DS_Store", false),
        ("packed", "attempt-1.log.gz", true),
    ] {
        let user = User::new("home");
        user.used();
        assert_eq!(user.uninstall(&["--keep-logs", "--yes"]).0, 0);
        fs::write(user.home.join("jobs/1").join(name), "x").unwrap();
        let (code, said) = user.uninstall(&["--yes"]);
        let left = files_in(&user.home);
        let expected: Vec<PathBuf> = stays
            .then(|| user.home.join("jobs/1").join(name))
            .into_iter()
            .collect();
        let is_named = expected
            .iter()
            .all(|p| said.contains(&format!("not ours, so it stays: {}", p.display())));
        if code != 0 || left != expected || !is_named || user.home.exists() != stays {
            failed.push(format!("{what}: {left:?}: {said}"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Two installations, and by mistake the second got the name of the first.
#[test]
fn the_registration_of_another_folder_stays() {
    let user = User::new("second");
    user.used();
    let command = user.with_command("bin");
    let plist = user.registered_for(&user.root.join("first"));
    let text = fs::read_to_string(&plist).unwrap();
    let (code, said) = user.uninstall(&["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert_eq!(
        fs::read_to_string(&plist).ok(),
        Some(text),
        "it starts the scheduler of another folder: {said}"
    );
    // And that one may well have been set up with the same command.
    assert!(command.exists() && said.contains("may need it"), "{said}");
}

/// The scheduler was ended while it set room aside.
#[test]
fn half_a_spare_file_is_not_left_as_something_of_others() {
    let user = User::new("home");
    user.used();
    fs::write(user.home.join("spare.tmp"), "x").unwrap();
    let (_, said) = user.uninstall(&["--yes"]);
    let next = smartqueue::folder::check(&Home::new(user.home.clone()));
    assert!(
        !user.home.exists() && next.is_ok(),
        "{said}\nand the next setup: {next:?}"
    );
}

/// The folder is ours, but not everything that is in the folders below it.
#[test]
fn what_others_have_put_next_to_the_output_stays() {
    let mut gone = Vec::new();
    for options in [&["--yes"][..], &["--keep-logs", "--yes"]] {
        let user = User::new("home");
        user.used();
        for name in [
            "jobs/1/notes.txt",
            "jobs/1/attempt-1.log.gz",
            "logs/diary.txt",
        ] {
            fs::write(user.home.join(name), "mine").unwrap();
        }
        let (_, said) = user.uninstall(options);
        for name in [
            "jobs/1/notes.txt",
            "jobs/1/attempt-1.log.gz",
            "logs/diary.txt",
        ] {
            if !user.home.join(name).exists() && !said.contains(name) {
                gone.push(format!("{options:?}: {name}"));
            }
        }
    }
    assert!(gone.is_empty(), "deleted without a word: {gone:#?}");
}

/// The jobs take much room, so their folder is on another disk, and a link
/// leads there. After removing everything it can be installed again.
#[test]
fn a_link_to_the_folder_of_all_jobs_is_not_in_the_way_afterwards() {
    let mut failed = Vec::new();
    for name in ["jobs", "logs"] {
        let user = User::new("home");
        user.used();
        let other = user.root.join("other-disk");
        fs::rename(user.home.join(name), &other).unwrap();
        std::os::unix::fs::symlink(&other, user.home.join(name)).unwrap();
        let (code, said) = user.uninstall(&["--yes"]);
        let next = smartqueue::folder::check(&Home::new(user.home.clone()));
        if next.is_err() {
            failed.push(format!(
                "{name}: ended with {code}, left: {:?}, the next setup: {next:?}\n{said}",
                left(&user.home)
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
