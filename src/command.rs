//! The command that people type, such as `~/.local/bin/smartqueue`. Somebody has
//! put it there by hand, so `uninstall` takes it away only if all of this is
//! true:
//!
//! - `setup` has been started from there, and has written that down;
//! - its folder was one for commands. In any other one it may be something that
//!   was built or downloaded, and that is not ours to delete;
//! - it is a file of its own: no link, and no second name of another file;
//! - no package manager that we know has put it there, because that would not
//!   hear of it;
//! - no other scheduler was set up with it, and nothing runs from it;
//! - it is, byte by byte, the program that `setup` has installed.
//!
//! Otherwise it stays, and we say where it is.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::reconcile::Paper;
use crate::folder;
use crate::mac::{disk, proc, sys};
use crate::name::NAME;
use crate::paths::Home;

/// Every place that `setup` was started from.
#[derive(Default, Serialize, Deserialize)]
struct Note {
    commands: Vec<Place>,
}

#[derive(Serialize, Deserialize)]
struct Place {
    path: PathBuf,
    in_folder_for_commands: bool,
}

/// `None`: there is none, or nobody can say what is in it.
fn read(home: &Home) -> Option<Note> {
    match disk::read_json(&home.command()) {
        Ok(Paper::Read(note)) => Some(note),
        _ => None,
    }
}

/// The folder without links on the way, but if the file itself is a link, that
/// has to be seen later on.
fn place(program: &Path) -> io::Result<PathBuf> {
    let name = program.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let folder = program.parent().unwrap_or(Path::new("/"));
    Ok(fs::canonicalize(folder)?.join(name))
}

/// Is it the copy that belongs to a scheduler, ours or another one?
pub fn is_a_copy(program: &Path) -> bool {
    let folder = place(program).ok().and_then(|p| Some(p.parent()?.into()));
    folder.is_some_and(|folder| folder::is_ours(&Home::new(folder)))
}

/// Where commands are: whatever is in `PATH`, and where the README puts it.
pub fn folders() -> Vec<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let user = env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin"));
    let all = env::split_paths(&path).chain(user);
    all.filter(|folder| folder.is_absolute()).collect()
}

/// Write down where `setup` was started from.
pub fn remember(home: &Home, program: &Path, folders: &[PathBuf]) -> io::Result<()> {
    if is_a_copy(program) {
        return Ok(());
    }
    let path = place(program)?;
    let is_here = |folder: &PathBuf| fs::canonicalize(folder).ok().as_deref() == path.parent();
    let in_folder_for_commands = folders.iter().any(is_here);
    let mut note = read(home).unwrap_or_default();
    note.commands.retain(|place| !is_gone(&place.path));
    match note.commands.iter_mut().find(|place| place.path == path) {
        Some(place) => place.in_folder_for_commands |= in_folder_for_commands,
        None => note.commands.push(Place {
            path,
            in_folder_for_commands,
        }),
    }
    disk::replace_for_good(&home.command(), &disk::to_json(&note)?)
}

fn is_gone(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Whether the scheduler with this folder was set up with this command, or
/// nobody can say.
pub fn may_need(home: &Home, command: &Path) -> bool {
    read(home).is_none_or(|note| note.commands.iter().any(|place| place.path == command))
}

/// What is there of all that was written down.
#[derive(Default)]
pub struct Found {
    pub ours: Vec<Ours>,
    /// These stay, for this reason.
    pub stay: Vec<(PathBuf, String)>,
    /// There is a program of ours, but nothing says where the command is.
    pub is_unknown: bool,
}

/// Looked at closely, and proven to be ours.
pub struct Ours {
    path: PathBuf,
    seen: Version,
}

/// Something else in its place, or another content, would show.
#[derive(PartialEq, Eq)]
struct Version {
    file: (u64, u64),
    size: u64,
    changed: (i64, i64),
}

impl Version {
    fn of(found: &fs::Metadata) -> Self {
        Version {
            file: (found.dev(), found.ino()),
            size: found.size(),
            changed: (found.ctime(), found.ctime_nsec()),
        }
    }
}

/// `needed`: why another scheduler may need it, if one does.
pub fn find(home: &Home, needed: impl Fn(&Path) -> Option<String>) -> Found {
    let mut all = Found::default();
    let Some(note) = read(home) else {
        all.is_unknown = home.program().exists();
        return all;
    };
    for place in note.commands {
        if is_gone(&place.path) {
            continue;
        }
        let checked = check(home, &place).and_then(|seen| match needed(&place.path) {
            Some(why) => Err(why),
            None => Ok(seen),
        });
        match checked {
            Ok(seen) => all.ours.push(Ours {
                path: place.path,
                seen,
            }),
            Err(why) => all.stay.push((place.path, why)),
        }
    }
    all
}

fn check(home: &Home, noted: &Place) -> Result<Version, String> {
    let path = &noted.path;
    let text = |error: io::Error| error.to_string();
    let found = fs::symlink_metadata(path).map_err(text)?;
    if found.is_symlink() {
        return Err("it is a link, as package managers make them".into());
    }
    if !found.is_file() {
        return Err("it is not a file".into());
    }
    if place(path).map_err(text)? != *path {
        return Err("a link leads there by now".into());
    }
    if !noted.in_folder_for_commands {
        return Err("its folder is not one for commands".into());
    }
    if is_a_copy(path) {
        return Err("it belongs to a scheduler".into());
    }
    if found.uid() != sys::user_id() {
        return Err("it belongs to another user".into());
    }
    if let Some(manager) = manager(path) {
        return Err(format!("{manager} has put it there"));
    }
    if found.nlink() != 1 {
        return Err("the same file has another name as well".into());
    }
    let same = || -> io::Result<bool> {
        let own = home.program();
        Ok(fs::metadata(&own)?.len() == found.len() && fs::read(path)? == fs::read(own)?)
    };
    match same() {
        Ok(true) => {}
        Ok(false) => return Err("it is not the version that is installed".into()),
        Err(error) => {
            return Err(format!(
                "it cannot be compared with the program that is installed: {error}"
            ));
        }
    }
    match proc::running_from(path) {
        Ok(None) => Ok(Version::of(&found)),
        Ok(Some(pid)) => Err(format!("process {pid} runs from it")),
        Err(error) => Err(format!(
            "it cannot be found out whether anything runs from it: {error}"
        )),
    }
}

/// Those that do not make a link, or whose files can be named without it.
fn manager(path: &Path) -> Option<&'static str> {
    let has = |name: &str| {
        path.components()
            .any(|part| part.as_os_str() == OsStr::new(name))
    };
    if has("Cellar") {
        return Some("Homebrew");
    }
    if path.starts_with("/nix") {
        return Some("Nix");
    }
    if path.starts_with("/opt/local") {
        return Some("MacPorts");
    }
    // It keeps a list next to the folder `bin`.
    let list = path.parent()?.parent()?.join(".crates.toml");
    let is_listed = match fs::read_to_string(list) {
        Err(error) => error.kind() != io::ErrorKind::NotFound,
        Ok(text) => text.contains(&format!("\"{NAME} ")),
    };
    is_listed.then_some("cargo")
}

impl Ours {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Only if it is still what we have looked at.
    pub fn remove(&self) -> io::Result<()> {
        let now = match fs::symlink_metadata(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            now => Version::of(&now?),
        };
        if now != self.seen {
            return Err(io::Error::other(
                "somebody has changed it meanwhile, so it stays",
            ));
        }
        fs::remove_file(&self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Machine {
        folder: TempDir,
        home: Home,
    }

    impl Machine {
        /// The program is installed, and somebody has put it at this place.
        fn new(tag: &str, command: &str) -> (Self, PathBuf) {
            let folder = TempDir::new(tag);
            let machine = Machine {
                home: Home::new(folder.path().join("home")),
                folder,
            };
            folder::claim(&machine.home).unwrap();
            fs::write(machine.home.program(), "the program").unwrap();
            let command = machine.put(command);
            (machine, command)
        }

        fn put(&self, command: &str) -> PathBuf {
            let command = self.folder.path().join(command);
            fs::create_dir_all(command.parent().unwrap()).unwrap();
            fs::write(&command, "the program").unwrap();
            command
        }

        /// `setup` was started from there, and this is where commands are.
        fn remember(&self, command: &Path, folder: &str) {
            let folders = [self.folder.path().join(folder)];
            remember(&self.home, command, &folders).unwrap();
        }

        /// Remove what may go. Why the others stay.
        fn stay(&self) -> Vec<String> {
            let found = find(&self.home, |_| None);
            for ours in found.ours {
                ours.remove().unwrap();
            }
            found.stay.into_iter().map(|(_, why)| why).collect()
        }
    }

    #[test]
    fn the_command_is_removed_if_it_is_ours() {
        let (machine, command) = Machine::new("command", "bin/smartqueue");
        assert!(machine.stay().is_empty() && command.exists(), "no note");
        assert!(find(&machine.home, |_| None).is_unknown);
        machine.remember(&command, "bin");
        // An update from our own copy says nothing about the command.
        machine.remember(&machine.home.program(), "home");
        assert!(machine.stay().is_empty());
        assert!(!command.exists());
        assert!(command.parent().unwrap().exists());
        assert!(machine.stay().is_empty(), "somebody was faster");
        assert!(machine.home.program().exists());
    }

    #[test]
    fn whatever_is_not_proven_to_be_ours_stays() {
        type Change = fn(&Path);
        let cases: [(&str, &str, Change); 11] = [
            ("not the version", "bin/x", |path| {
                fs::write(path, "the_program").unwrap()
            }),
            ("it is a link", "bin/x", |path| {
                fs::rename(path, path.with_extension("1")).unwrap();
                symlink(path.with_extension("1"), path).unwrap();
            }),
            ("a link leads there", "bin/x", |path| {
                let folder = path.parent().unwrap();
                fs::rename(folder, folder.with_file_name("other")).unwrap();
                symlink(folder.with_file_name("other"), folder).unwrap();
            }),
            ("another name", "bin/x", |path| {
                fs::hard_link(path, path.with_extension("1")).unwrap()
            }),
            ("not a file", "bin/x", |path| {
                fs::remove_file(path).unwrap();
                fs::create_dir(path).unwrap();
            }),
            ("Homebrew", "bin/Cellar/smartqueue", |_| ()),
            ("cargo", "tools/bin/smartqueue", |path| {
                let list = path.parent().unwrap().with_file_name(".crates.toml");
                let text = "[v1]\n\"smartqueue 0.1.0 (path+file:///x)\" = [\"smartqueue\"]\n";
                fs::write(list, text).unwrap();
            }),
            ("cannot be compared", "bin/x", |path| {
                fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
            }),
            ("cannot be compared", "bin/x", |path| {
                fs::remove_file(path.parent().unwrap().with_file_name("home/smartqueue")).unwrap()
            }),
            ("belongs to a scheduler", "bin/x", |path| {
                folder::put_sign(&Home::new(path.parent().unwrap().into())).unwrap()
            }),
            ("not one for commands", "release/x", |_| ()),
        ];
        for (expected, place, change) in cases {
            let (machine, command) = Machine::new("command-stays", place);
            let folder = Path::new(place).parent().unwrap().to_str().unwrap();
            let folder = if folder == "release" { "bin" } else { folder };
            machine.remember(&command, folder);
            change(&command);
            let why = machine.stay();
            assert!(fs::symlink_metadata(&command).is_ok(), "{expected}: gone");
            assert!(
                why.len() == 1 && why[0].contains(expected),
                "{expected}: {why:?}"
            );
        }
    }

    /// Homebrew offers two ways to its files, and both are links.
    #[test]
    fn a_link_on_the_way_does_not_hide_whose_it_is() {
        let (machine, command) = Machine::new("command-way", "Cellar/smartqueue/1/bin/smartqueue");
        let way = machine.folder.path().join("opt");
        symlink(command.parent().unwrap(), &way).unwrap();
        machine.remember(&way.join("smartqueue"), "opt");
        let why = machine.stay();
        assert!(why.len() == 1 && why[0].contains("Homebrew"), "{why:?}");
        assert!(command.exists());
    }

    /// An update is tried from the folder in which it was built.
    #[test]
    fn a_second_place_does_not_make_us_forget_the_first() {
        let (machine, command) = Machine::new("command-two", "bin/smartqueue");
        let built = machine.put("target/release/smartqueue");
        let gone = machine.put("old/smartqueue");
        for path in [&command, &gone, &built, &built] {
            machine.remember(path, "bin");
            let _ = fs::remove_file(&gone);
        }
        let note = read(&machine.home).unwrap();
        assert_eq!(note.commands.len(), 2, "what is gone is not kept");
        let why = machine.stay();
        assert!(!command.exists() && built.exists());
        assert!(why.len() == 1 && why[0].contains("for commands"), "{why:?}");
    }

    #[test]
    fn a_command_that_another_scheduler_was_set_up_with_is_known() {
        let (machine, command) = Machine::new("command-other", "bin/smartqueue");
        let other = Home::new(machine.folder.path().join("other"));
        let command = place(&command).unwrap();
        assert!(may_need(&other, &command), "nobody can say");
        folder::claim(&other).unwrap();
        remember(&other, &machine.put("two/smartqueue"), &[]).unwrap();
        assert!(!may_need(&other, &command));
        remember(&other, &command, &[]).unwrap();
        assert!(may_need(&other, &command));
        machine.remember(&command, "bin");
        let found = find(&machine.home, |_| Some("it is needed".into()));
        assert!(found.ours.is_empty() && found.stay.len() == 1);
        assert!(command.exists());
    }

    /// The question may stay on the screen for hours.
    #[test]
    fn what_has_changed_since_it_was_looked_at_stays() {
        let (machine, command) = Machine::new("command-later", "bin/smartqueue");
        machine.remember(&command, "bin");
        let found = find(&machine.home, |_| None);
        fs::remove_file(&command).unwrap();
        fs::write(&command, "the program").unwrap();
        assert!(found.ours[0].remove().is_err());
        assert!(command.exists());
    }

    #[test]
    fn a_note_that_makes_no_sense_proves_nothing() {
        let (machine, command) = Machine::new("command-note", "bin/smartqueue");
        fs::write(machine.home.command(), command.to_str().unwrap()).unwrap();
        assert!(machine.stay().is_empty() && command.exists());
        assert!(find(&machine.home, |_| None).is_unknown);
        machine.remember(&command, "bin");
        assert!(machine.stay().is_empty() && !command.exists());
    }
}
