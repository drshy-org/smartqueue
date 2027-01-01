//! The configuration file and the copy of it that is in use. Only `reload`
//! makes the second one follow the first, so that a file that is half edited
//! never counts, not even if the machine restarts at that moment.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

use crate::comments;
use crate::config::{self, Applied, Fault, Machine};
use crate::core::rules::Rules;
use crate::mac::disk::{self, Prepared};
use crate::mac::memory::MacMemory;
use crate::name::{NAME, VERSION};
use crate::paths::Home;
use crate::ports::MemoryReader;
use crate::proto::{Answerer, ConfigReply, ErrorReply, SettingReply, SettingsReply, Source};
use crate::sched::{ConfigFault, MachineState};

/// The last line of the copy. Without it the copy is not complete.
const COMPLETE: &str = "# This copy is complete. Only `reload` writes it.\n";

fn complete(text: &str) -> String {
    let line_end = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    format!("{text}{line_end}{COMPLETE}")
}

fn copy(home: &Home, text: &str) -> io::Result<()> {
    disk::replace_for_good(&home.applied_config(), complete(text).as_bytes())
}

/// What the file said when it was put into use.
fn in_use(home: &Home) -> io::Result<String> {
    let mut text = fs::read_to_string(home.applied_config())?;
    match text.strip_suffix(COMPLETE).map(str::len) {
        Some(length) => text.truncate(length),
        None => return Err(io::Error::other("its end is missing")),
    }
    Ok(text)
}

/// What has to be known about it to read the settings, without the scheduler.
pub fn this_machine(home: &Home) -> io::Result<Machine> {
    Ok(Machine {
        total_mb: MacMemory::new()?.read()?.total >> 20,
        disk_mb: disk::space(home.root())?.total_mb,
        gpu_limit_mb: None,
    })
}

/// What a scheduler works with.
#[derive(Clone, Debug)]
pub struct InUse {
    pub rules: Rules,
    /// Which of them somebody has chosen. The others are the first values.
    pub keys: BTreeSet<String>,
    pub fault: Option<ConfigFault>,
}

/// `is_new`: nothing has ever been kept in this folder. Then the first copy is
/// made now. Later a missing copy means that something is wrong.
pub fn at_start(home: &Home, machine: &Machine, is_new: bool) -> InUse {
    let mut failed = None;
    if is_new && !home.applied_config().exists() {
        failed = begin(home, machine).err();
    }
    read(home, machine, failed)
}

/// `failed`: why there is no copy yet, if that is known.
fn read(home: &Home, machine: &Machine, failed: Option<String>) -> InUse {
    let text = in_use(home);
    // The copy leaves out some that have their first value anyway.
    let left_out = fs::read_to_string(home.config()).ok().and_then(|file| {
        let keys = |text: &str| Some(config::read(text, machine)?.keys);
        let copied = keys(&config::changes(&file, machine))?;
        Some(&keys(&file)? - &copied)
    });
    let left_out = left_out.unwrap_or_default();
    let (rules, keys, fault) = match config::applied(text, machine) {
        Applied::Fine(loaded) => (loaded.rules, &loaded.keys | &left_out, None),
        Applied::OrderUnknown(loaded, why) => {
            let text = format!("{why}; the usual order is used instead");
            let fault = ConfigFault {
                text,
                closed: false,
            };
            let mut keys = &loaded.keys | &left_out;
            keys.remove("order");
            (loaded.rules, keys, Some(fault))
        }
        Applied::Broken(rules, why) => {
            let why = failed.unwrap_or(why);
            let fault = ConfigFault {
                text: format!("{why}; nothing starts until `{NAME} reload` has succeeded"),
                closed: true,
            };
            (rules, BTreeSet::new(), Some(fault))
        }
    };
    InUse { rules, keys, fault }
}

fn begin(home: &Home, machine: &Machine) -> Result<(), String> {
    if !home.config().exists() {
        disk::replace(&home.config(), config::TEMPLATE.as_bytes()).map_err(|e| e.to_string())?;
    }
    let text = fs::read_to_string(home.config()).map_err(|e| e.to_string())?;
    config::parse(&text, machine).map_err(|fault| in_file(&fault))?;
    copy(home, &config::changes(&text, machine)).map_err(|e| e.to_string())
}

fn in_file(fault: &Fault) -> String {
    format!("the configuration file is wrong, {fault}")
}

/// Put the file into use as it is now, or leave everything as it is.
pub fn reload(home: &Home, machine: &Machine) -> Result<config::Loaded, ErrorReply> {
    let bad = |what: String| {
        ErrorReply::new(
            "bad_config",
            what,
            "correct it and run reload again; until then the old settings stay in use",
        )
    };
    let path = home.config();
    let text = fs::read_to_string(&path)
        .map_err(|e| bad(format!("{} cannot be read: {e}", path.display())))?;
    let loaded = config::parse(&text, machine).map_err(|fault| bad(in_file(&fault)))?;
    copy(home, &config::changes(&text, machine)).map_err(|e| {
        ErrorReply::new(
            "cannot_save",
            format!("the new settings cannot be saved, so the old ones stay in use: {e}"),
            "make room on the disk, then run reload again",
        )
    })?;
    Ok(loaded)
}

/// After an update: the first values and the explanations in the file are those
/// of this version from now on, see [`comments`]. Says where the file is kept as
/// it was, or `None` if there was nothing to do.
pub fn renew_comments(home: &Home, machine: &Machine) -> io::Result<Option<PathBuf>> {
    let path = home.config();
    let about = match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        about => about?,
    };
    // Whoever has put a link there looks after the file in another place.
    if !about.is_file() || about.nlink() > 1 {
        return Ok(None);
    }
    let bytes = fs::read(&path)?;
    let Some(new) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| Some((text, comments::renewed(text, machine)?)))
    else {
        return Ok(None);
    };
    let (text, new) = new;
    let kept = home.config_before_upgrade();
    disk::replace_for_good(&kept, &bytes)?;
    let file = Prepared::new(&path, new.as_bytes(), about.permissions())?;
    let copied = in_use(home).ok();
    let private = fs::Permissions::from_mode(0o600);
    let new_copy = complete(&config::changes(&new, machine));
    let new_copy = Prepared::new(&home.applied_config(), new_copy.as_bytes(), private)?;
    // All of that takes a moment. If somebody has just saved the file or has run
    // `reload`, nothing happens, and the next update comes.
    if fs::read(&path)? != bytes || in_use(home).ok() != copied {
        return Ok(None);
    }
    file.put_in_place()?;
    // Whoever has forgotten to `reload` before is still told so.
    if copied.is_some_and(|copied| !config::changed(text, &copied, machine)) {
        new_copy.put_in_place()?;
    }
    Ok(Some(kept))
}

/// All of them, and where each comes from.
fn list(rules: &Rules, keys: &BTreeSet<String>, machine: &Machine) -> Vec<SettingReply> {
    let first = config::values(&config::defaults(machine));
    let mut first: BTreeMap<_, _> = first.into_iter().collect();
    let all = config::values(rules).into_iter();
    all.map(|(name, value)| SettingReply {
        value,
        from: if keys.contains(&name) {
            Source::File
        } else {
            Source::Default
        },
        default: first.remove(&name),
        now: None,
        name,
    })
    .collect()
}

/// What the scheduler works with, from the scheduler itself.
pub fn show(
    home: &Home,
    machine: &Machine,
    rules: &Rules,
    keys: &BTreeSet<String>,
    state: &MachineState,
) -> SettingsReply {
    let mut settings = list(rules, keys, machine);
    let now = [
        ("gpu_slots", Some(state.gpu.slots.into())),
        ("gpu_mem_limit", state.gpu.limit_mb.map(config::size_value)),
    ];
    for (name, now) in now {
        let setting = settings.iter_mut().find(|one| one.name == name);
        if let Some(setting) = setting {
            setting.now = now.filter(|now| *now != setting.value);
        }
    }
    let faults = state.alarms.iter().filter(|alarm| alarm.kind == "config");
    SettingsReply {
        answered_by: Answerer::Scheduler,
        version: VERSION.into(),
        file: home.config().to_string_lossy().into_owned(),
        changed: describe(home, rules, machine).changed,
        settings,
        notes: faults.map(|alarm| alarm.text.clone()).collect(),
    }
}

/// The same from the files, because the scheduler could not be asked. `None`:
/// there has never been one here.
pub fn from_files(home: &Home, machine: &Machine, why: &str) -> Option<SettingsReply> {
    if !home.applied_config().exists() && !home.ledger().exists() {
        return None;
    }
    let in_use = read(home, machine, None);
    let note = format!(
        "read from the files, because the scheduler could not be asked ({why}). So this is what a scheduler of version {VERSION} takes when it starts"
    );
    let fault = in_use.fault.map(|fault| fault.text);
    Some(SettingsReply {
        answered_by: Answerer::Files,
        version: VERSION.into(),
        file: home.config().to_string_lossy().into_owned(),
        changed: describe(home, &in_use.rules, machine).changed,
        settings: list(&in_use.rules, &in_use.keys, machine),
        notes: [note].into_iter().chain(fault).collect(),
    })
}

pub fn describe(home: &Home, rules: &Rules, machine: &Machine) -> ConfigReply {
    let file = fs::read_to_string(home.config()).unwrap_or_default();
    ConfigReply {
        order: rules
            .order
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect(),
        changed: config::changed(&file, &in_use(home).unwrap_or_default(), machine),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    const MACHINE: Machine = Machine {
        total_mb: 65_536,
        disk_mb: 1_000_000,
        gpu_limit_mb: None,
    };

    #[test]
    fn only_a_reload_changes_the_settings_in_use() {
        let dir = TempDir::new("settings");
        let home = Home::new(dir.path().to_owned());
        let slots = |found: InUse| (found.rules.gpu_slots, found.fault);
        assert_eq!(slots(at_start(&home, &MACHINE, true)), (None, None));
        let rules = Rules::for_machine(65_536, 1_000_000);
        assert!(!describe(&home, &rules, &MACHINE).changed);

        fs::write(home.config(), "gpu_slots = 3\n").unwrap();
        assert!(describe(&home, &rules, &MACHINE).changed);
        assert_eq!(slots(at_start(&home, &MACHINE, false)), (None, None));
        assert_eq!(reload(&home, &MACHINE).unwrap().rules.gpu_slots, Some(3));
        assert_eq!(slots(at_start(&home, &MACHINE, false)), (Some(3), None));

        fs::write(home.config(), "gpu_slots = 1\nreserve = 0\n").unwrap();
        let error = reload(&home, &MACHINE).unwrap_err();
        assert_eq!(error.code, "bad_config");
        assert!(error.message.contains("line 2"), "{}", error.message);
        assert_eq!(slots(at_start(&home, &MACHINE, false)), (Some(3), None));
    }

    #[test]
    fn the_copy_leaves_out_what_an_earlier_version_may_not_know() {
        let dir = TempDir::new("settings");
        let home = Home::new(dir.path().to_owned());
        fs::write(home.config(), "log_keep = \"24h\"\ngpu_slots = 3\n").unwrap();
        let rules = reload(&home, &MACHINE).unwrap().rules;
        let copy = in_use(&home).unwrap();
        assert_eq!(copy, "#log_keep = \"24h\"\ngpu_slots = 3\n");
        assert!(!describe(&home, &rules, &MACHINE).changed);
        // As an earlier version has left it.
        super::copy(&home, "log_keep = \"24h\"\ngpu_slots = 3\n").unwrap();
        assert!(!describe(&home, &rules, &MACHINE).changed);
    }

    fn source(all: &SettingsReply, name: &str) -> Source {
        let found = all.settings.iter().find(|one| one.name == name);
        found.unwrap().from
    }

    #[test]
    fn it_is_known_who_has_chosen_a_setting() {
        let dir = TempDir::new("settings");
        let home = Home::new(dir.path().to_owned());
        assert!(from_files(&home, &MACHINE, "it is away").is_none());
        let first = at_start(&home, &MACHINE, true);
        assert!(first.keys.is_empty());
        // One that has its first value, and that the copy leaves out.
        let text = "log_keep = \"24h\"\ngpu_slots = 3\nshares.license = 2\n";
        fs::write(home.config(), text).unwrap();
        let of_file = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        let all: BTreeSet<_> = of_file(&["gpu_slots", "log_keep", "shares", "shares.license"]);
        assert_eq!(reload(&home, &MACHINE).unwrap().keys, all);
        assert_eq!(at_start(&home, &MACHINE, false).keys, all);
        let shown = from_files(&home, &MACHINE, "it is away").unwrap();
        assert!(!shown.changed && shown.notes[0].contains("it is away"));
        assert_eq!(source(&shown, "log_keep"), Source::File);
        assert_eq!(source(&shown, "shares.gpu"), Source::Default);
        assert_eq!(source(&shown, "reserve"), Source::Default);
        // What nobody has put into use does not count.
        fs::write(home.config(), "reserve = 12\n").unwrap();
        let shown = from_files(&home, &MACHINE, "").unwrap();
        assert!(shown.changed);
        assert_eq!(source(&shown, "reserve"), Source::Default);
        assert_eq!(source(&shown, "gpu_slots"), Source::File);
        // It is still known who has written the one that the copy leaves out.
        assert_eq!(source(&shown, "log_keep"), Source::Default);
        fs::write(home.config(), format!("{text}# a note\n")).unwrap();
        let shown = from_files(&home, &MACHINE, "").unwrap();
        assert!(shown.changed);
        assert_eq!(source(&shown, "log_keep"), Source::File);
        // A rule of a newer version.
        super::copy(&home, "order = [\"level\", \"beauty\"]\n").unwrap();
        let shown = from_files(&home, &MACHINE, "").unwrap();
        assert_eq!(source(&shown, "order"), Source::Default);
        assert!(shown.notes[1].contains("beauty"), "{:?}", shown.notes);
        // The copy has been lost.
        fs::write(home.ledger(), "").unwrap();
        fs::remove_file(home.applied_config()).unwrap();
        let shown = from_files(&home, &MACHINE, "").unwrap();
        assert!(
            shown.notes[1].contains("nothing starts"),
            "{:?}",
            shown.notes
        );
    }

    const OLDER: &str = include_str!("testdata/config-older.toml");

    /// The file as people keep it, and the copy as it was made from it.
    #[test]
    fn an_update_renews_the_comments_and_nothing_else() {
        let dir = TempDir::new("settings");
        let home = Home::new(dir.path().to_owned());
        let read = |path| fs::read_to_string(path).unwrap();
        let renew = || renew_comments(&home, &MACHINE).unwrap();
        assert_eq!(renew(), None, "there is no file");
        let mine = OLDER.replace("#gpu_slots = \"auto\"", "gpu_slots = 3\n#keep = \"it\"");
        let mine = format!("{mine}\n# mine\n");
        fs::write(home.config(), &mine).unwrap();
        let rights = fs::Permissions::from_mode(0o640);
        fs::set_permissions(home.config(), rights.clone()).unwrap();
        reload(&home, &MACHINE).unwrap();
        let before = at_start(&home, &MACHINE, false);

        assert_eq!(renew(), Some(home.config_before_upgrade()));
        assert_eq!(read(home.config_before_upgrade()), mine);
        let new = read(home.config());
        assert!(new.contains("gpu_slots = 3\n#keep = \"it\"\n") && new.contains("\n# mine\n"));
        assert!(new.contains("#log_max = \"50 MB\"") && !new.contains("100 MB"));
        assert_eq!(
            fs::metadata(home.config()).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let after = at_start(&home, &MACHINE, false);
        assert_eq!(before.keys, after.keys);
        assert_eq!(
            config::what_counts(&before.rules),
            config::what_counts(&after.rules)
        );
        assert!(
            !describe(&home, &after.rules, &MACHINE).changed,
            "nobody has to reload"
        );
        assert_eq!(renew(), None);
        assert_eq!(
            read(home.config_before_upgrade()),
            mine,
            "still the one from before"
        );
        let others = fs::read_dir(home.root()).unwrap().count();
        assert_eq!(others, 3, "nothing is left lying around");
    }

    #[test]
    fn a_change_that_nobody_has_put_into_use_yet_still_waits() {
        let dir = TempDir::new("settings");
        let home = Home::new(dir.path().to_owned());
        fs::write(home.config(), OLDER).unwrap();
        reload(&home, &MACHINE).unwrap();
        fs::write(home.config(), format!("reserve = 12\n{OLDER}")).unwrap();
        let copy = in_use(&home).unwrap();
        assert!(renew_comments(&home, &MACHINE).unwrap().is_some());
        assert_eq!(in_use(&home).unwrap(), copy);
        let rules = at_start(&home, &MACHINE, false).rules;
        assert!(describe(&home, &rules, &MACHINE).changed);
        assert_ne!(rules.reserve_mb, 12 * 1_024);
        assert_eq!(
            reload(&home, &MACHINE).unwrap().rules.reserve_mb,
            12 * 1_024
        );
    }

    #[test]
    fn a_file_that_belongs_somewhere_else_or_is_half_written_stays() {
        let dir = TempDir::new("settings");
        let home = Home::new(dir.path().to_owned());
        let renew = || renew_comments(&home, &MACHINE).unwrap();
        let other = dir.path().join("mine.toml");
        fs::write(&other, OLDER).unwrap();
        std::os::unix::fs::symlink(&other, home.config()).unwrap();
        assert_eq!(renew(), None);
        fs::remove_file(home.config()).unwrap();
        fs::hard_link(&other, home.config()).unwrap();
        assert_eq!(renew(), None);
        assert_eq!(fs::read_to_string(&other).unwrap(), OLDER);
        fs::remove_file(home.config()).unwrap();
        for text in [format!("{OLDER}reserve = \n").as_bytes(), b"# \xff\n"] {
            fs::write(home.config(), text).unwrap();
            assert_eq!(renew(), None);
            assert_eq!(fs::read(home.config()).unwrap(), text);
        }
        assert!(!home.config_before_upgrade().exists());
    }

    /// It cannot be put in its place. Then the copy still belongs to the file.
    #[test]
    fn if_it_fails_everything_is_as_before() {
        let dir = TempDir::new("settings");
        let home = Home::new(dir.path().to_owned());
        fs::write(home.config(), OLDER).unwrap();
        reload(&home, &MACHINE).unwrap();
        let copy = in_use(&home).unwrap();
        let lock = |word| {
            let mut command = std::process::Command::new("/usr/bin/chflags");
            assert!(
                command
                    .arg(word)
                    .arg(home.config())
                    .status()
                    .unwrap()
                    .success()
            );
        };
        lock("uchg");
        let done = renew_comments(&home, &MACHINE);
        lock("nouchg");
        assert!(done.is_err(), "{done:?}");
        assert_eq!(in_use(&home).unwrap(), copy);
        assert_eq!(fs::read_to_string(home.config()).unwrap(), OLDER);
        let others = fs::read_dir(home.root()).unwrap().count();
        assert_eq!(others, 3, "nothing is left lying around");
    }

    #[test]
    fn a_missing_copy_is_only_normal_the_first_time() {
        let dir = TempDir::new("settings");
        let home = Home::new(dir.path().to_owned());
        let found = at_start(&home, &MACHINE, false);
        assert!(found.fault.unwrap().closed);
        assert!(!home.applied_config().exists());
        // Somebody has written the file before the first start, with a mistake.
        fs::write(home.config(), "nonsense = 1\n").unwrap();
        let fault = at_start(&home, &MACHINE, true).fault.unwrap();
        assert!(fault.closed && fault.text.contains("line 1"), "{fault:?}");
        assert!(!home.applied_config().exists());
        fs::write(home.config(), "").unwrap();
        reload(&home, &MACHINE).unwrap();
        assert!(at_start(&home, &MACHINE, false).fault.is_none());
    }
}
