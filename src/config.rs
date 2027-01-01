//! From the text of the configuration file to the numbers that the rules use.
//!
//! A file is taken as a whole or not at all. If anything in it is wrong, the
//! settings in use stay as they are, and the answer names the line.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use serde_json::Value;
use toml::Spanned;
use toml::de::{DeString, DeTable, DeValue};

use crate::core::gpu;
use crate::core::order::{RULES, Rule};
use crate::core::rules::{GPU_MEM_PERCENT, Rules, Shift, percent};
use crate::core::shares;

/// What has to be known about the machine to judge the numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Machine {
    pub total_mb: u64,
    pub disk_mb: u64,
    /// What macOS lets the GPU use. `None`: not known.
    pub gpu_limit_mb: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// The first line is 1.
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for Fault {}

#[derive(Clone, Debug)]
pub struct Loaded {
    pub rules: Rules,
    /// What the text itself says, by the names that [`values`] uses.
    pub keys: BTreeSet<String>,
    /// Allowed, but worth telling whoever wrote it.
    pub hints: Vec<String>,
}

/// What became of the settings in use when they were read again at the start.
#[derive(Clone, Debug)]
pub enum Applied {
    Fine(Loaded),
    /// Only `order` names a rule that this version does not have. The usual
    /// order takes its place, and jobs are started. The text says why.
    OrderUnknown(Loaded, String),
    /// The first values take their place. They are good enough to watch over
    /// memory, but nobody has chosen them, so nothing may be started.
    Broken(Rules, String),
}

pub fn defaults(machine: &Machine) -> Rules {
    Rules::for_machine(machine.total_mb, machine.disk_mb)
}

/// For a file that somebody wants to put into use.
pub fn parse(text: &str, machine: &Machine) -> Result<Loaded, Fault> {
    let reader = Reader::read(text, machine, false)?;
    Ok(reader.loaded)
}

/// What this text says, without looking for the folders in it. `None` if
/// something is wrong with it.
pub fn read(text: &str, machine: &Machine) -> Option<Loaded> {
    let reader = Reader::new(text, machine, true, None).ok()?;
    Some(reader.loaded)
}

/// For the copy of the settings in use, when the scheduler starts.
pub fn applied(text: io::Result<String>, machine: &Machine) -> Applied {
    let broken = |why| Applied::Broken(defaults(machine), why);
    let text = match text {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return broken("the file with the settings in use is missing".into());
        }
        Err(error) => {
            return broken(format!(
                "the file with the settings in use cannot be read: {error}"
            ));
        }
    };
    match Reader::read(&text, machine, true) {
        Err(fault) => broken(fault.to_string()),
        Ok(Reader {
            loaded,
            unknown_rule: Some(why),
            ..
        }) => Applied::OrderUnknown(loaded, why),
        Ok(reader) => Applied::Fine(reader.loaded),
    }
}

/// Whether the file has been changed since it was put into use. Even a new
/// comment counts: better one reload too many than a change that is forgotten.
pub fn changed(file: &str, in_use: &str, machine: &Machine) -> bool {
    let is_same = |one: &str, other: &str| one.trim_end() == other.trim_end();
    // An earlier version may have written the copy.
    !is_same(file, in_use) && !is_same(&changes(file, machine), &changes(in_use, machine))
}

/// The same text, but a key that an earlier version does not know is turned
/// into a comment if it has its first value. If that version is put back, it
/// reads this copy, and it would refuse the key. So the key should only be there
/// if it matters.
pub fn changes(text: &str, machine: &Machine) -> String {
    let Ok(all) = Reader::new(text, machine, true, None) else {
        return text.to_owned();
    };
    let mut short = String::new();
    for (line, n) in text.split_inclusive('\n').zip(1..) {
        if all.usual.iter().any(|lines| lines.contains(&n)) {
            short.push('#');
        }
        short.push_str(line);
    }
    let counts = what_counts(&all.loaded.rules);
    match Reader::new(&short, machine, true, None) {
        Ok(other) if what_counts(&other.loaded.rules) == counts => short,
        _ => text.to_owned(),
    }
}

/// To compare rules.
pub fn what_counts(rules: &Rules) -> String {
    let mut rest = rules.clone();
    let order: Vec<_> = rest.order.drain(..).map(|(name, _)| name).collect();
    format!("{order:?} {rest:?}")
}

/// What the file looks like at first. Nothing in it is set, so that a later
/// version may bring better first values. Prose has a space after the `#`, and
/// a key has none.
pub const TEMPLATE: &str = concat!(
    "# The settings of ",
    env!("CARGO_PKG_NAME"),
    r##".
# To change one, remove the `#` in front of it. The values here are those that
# count as long as nothing else is set. A change counts after `reload`. If there
# is a mistake in this file, `reload` names the line, and nothing changes.
#
# Sizes: "10 GB", "512 MB" or just 10, which means GB.
# Times: "500ms", "90s", "15m", "2h" or "30d".


# --- Memory ---

# This much memory stays free when a job is started, as a share of all memory or as a size.
#reserve = "15%"
# With less than this and one more sign of trouble, a job is stopped. Not more than `reserve`.
#danger_line = "15%"
# If macOS warns and has to bring back more memory pages a second than this, three times in a row, nothing is started.
#page_rate_yellow = 10_000
# More memory pages a second than this are a sign of trouble.
#page_rate_red = 50_000
# If swap grows by this much in 20 seconds, that is a sign of trouble. After a quarter of it nothing is started.
#swap_growth = "1 GB"
# How often to look at the memory.
#check_every = "1s"


# --- Starting and stopping ---

# A start that takes longer than this has failed.
#start_timeout = "30s"
# After so many failed starts in a row the job has failed.
#max_start_failures = 3
# A job that is asked to stop gets this long to finish. Then it is ended by force, unless it uses the GPU.
#stop_grace = "10s"
# The same, when memory is so short that macOS calls it critical.
#stop_grace_critical = "3s"
# After a job has been stopped, wait this long before deciding whether to stop another one.
#settle = "10s"
# If a job that was asked to stop is still there after this time, another one may be stopped.
#stuck_after = "60s"
# The same, when memory is critical.
#stuck_after_critical = "10s"
# When the command of a job has ended, processes that it left behind get this long to end as well.
#leftover_wait = "10s"
# A job that was stopped to save memory runs again after memory has been fine for this long.
#calm_before_rerun = "30s"
# The same, for a job that has been stopped twice.
#calm_before_rerun_second = "5m"
# A job that has been stopped so many times to save memory is given up.
#max_memory_stops = 3
# A job that has been interrupted so many times, for example by restarts, does not run again by itself.
#max_interruptions = 3
# A job that uses this much more memory than it asked for is stopped before others of the same level.
#over_request = "25%"
# When memory runs out, stopping a job waits this long at most for the records to be written.
#ledger_wait = "2s"


# --- Who goes first ---

# Compared from left to right: the level of the job, then submitters in turn. First come, first served always comes last.
#order = ["level", "turns"]
# When a job has waited this long, what it needs is kept free for it until it starts: first its shares, then memory.
#big_job_wait = "15m"
# The same, when so many later jobs have been started before it that use something it lacks.
#big_job_passes = 5


# --- GPU ---

# So many jobs can be on the GPU at the same time, however small their shares are. "auto" is 4, or less if the machine has restarted unexpectedly with fewer.
#gpu_slots = "auto"
# What a job takes of the GPU if it uses it and does not say how much. How much there is stands at the end of this file.
#gpu_share_default = 50
# GPU jobs that run at the same time get this much memory together: a size, or a share of what macOS lets the GPU use. "auto" is "80%".
#gpu_mem_limit = "auto"
# Whether a GPU job may be stopped to save memory.
#gpu_auto_stop = false
# Give a warning if this much more memory is locked after the last GPU job than before the first one.
#gpu_leak_alarm = "4 GB"
# That warning comes if it is still so after this time.
#gpu_leak_alarm_after = "10m"
# If the machine restarts unexpectedly so many times in 24 hours during GPU jobs, no more are started until you allow it.
#gpu_crash_hold = 2


# --- Alarms, disk and logs ---

# Give a warning when a job has been running for this long. It is not stopped.
#long_run_alarm = "12h"
# With less free disk space than this, old logs are deleted; if that is not enough, nothing is started. "auto" is 40 GB, or a tenth of a small disk.
#disk_min = "auto"
# Of a log that gets longer than this, only the last part is kept.
#log_max = "50 MB"
# So long after the end of a job, its logs are deleted. What is known about the job stays.
#log_keep = "24h"
# When all logs together take more than this, the oldest are deleted earlier. If the disk is nearly full, so are those of jobs that ended more than an hour ago.
#log_total = "5 GB"
# So many days after its end, a job is deleted with everything that is known about it.
#keep_days = 30
# When so many jobs have not ended yet, no more are accepted.
#max_unfinished = 1_000


# --- Folders ---

# Jobs in these folders count one level higher ("raise") or lower ("lower"). Leave this at the end of the file.
#[folder_level]
# "/Users/me/website" = "raise"
# "/Users/me/archive" = "lower"


# --- Shares ---

# How much there is of what jobs take a share of. `gpu` is always there. Up to 8 others can be added, for whatever only so many jobs can use at once. Leave this at the end as well.
#[shares]
# Nothing is measured here: GPU jobs run at the same time as long as their shares together are not more than this.
#gpu = 100
# license = 2
"##
);

const GB: u64 = 1024;
const SECOND: u64 = 1_000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// What the first version that anybody has installed does not know.
pub const NEW: [&str; 3] = ["log_keep", "gpu_share_default", "shares"];

struct Reader<'a> {
    text: &'a str,
    machine: &'a Machine,
    /// Everything in this text was right once. What an update has made wrong
    /// since then is worked around where that is safe.
    in_use: bool,
    /// Where each key stands.
    lines: BTreeMap<String, usize>,
    loaded: Loaded,
    unknown_rule: Option<String>,
    /// How long looking for folders may still take in all. `None`: they are not
    /// looked for.
    patience: Option<Duration>,
    /// These lines set what counts anyway, and are not for every version.
    usual: Vec<RangeInclusive<usize>>,
}

/// Longer than any drive needs that still answers.
const PATIENCE: Duration = Duration::from_secs(2);

const NEARLY_ALL: &str = "`gpu_mem_limit` is more than 90% of what macOS lets the GPU use. When that is nearly full, some machines have restarted by themselves";

impl<'a> Reader<'a> {
    fn read(text: &'a str, machine: &'a Machine, in_use: bool) -> Result<Self, Fault> {
        Self::new(text, machine, in_use, Some(PATIENCE))?.done()
    }

    fn new(
        text: &'a str,
        machine: &'a Machine,
        in_use: bool,
        patience: Option<Duration>,
    ) -> Result<Self, Fault> {
        let table = DeTable::parse(text).map_err(|error| not_toml(text, &error))?;
        let mut reader = Reader {
            text,
            machine,
            in_use,
            lines: BTreeMap::new(),
            loaded: Loaded {
                rules: defaults(machine),
                keys: BTreeSet::new(),
                hints: Vec::new(),
            },
            unknown_rule: None,
            patience,
            usual: Vec::new(),
        };
        let mut counts = what_counts(&reader.loaded.rules);
        for (key, value) in from_top_to_bottom(table.get_ref()) {
            let line = line_at(text, key.span().start);
            reader.lines.insert(key.get_ref().to_string(), line);
            reader.take(key, value)?;
            let after = what_counts(&reader.loaded.rules);
            if after == counts && reader.unknown_rule.is_none() {
                reader.note_usual(key, value);
            }
            counts = after;
        }
        reader.loaded.keys = reader.lines.keys().cloned().collect();
        Ok(reader)
    }

    fn done(mut self) -> Result<Self, Fault> {
        self.compare()?;
        Ok(self)
    }

    fn note_usual(&mut self, key: &Spanned<DeString>, value: &Spanned<DeValue>) {
        let text = self.text;
        let name = key.get_ref();
        let is_percent = value.get_ref().as_str().is_some_and(|v| v.contains('%'));
        if !NEW.contains(&&**name) && !(name == "gpu_mem_limit" && is_percent) {
            return;
        }
        let lines = |key: &Spanned<DeString>, value: &Spanned<DeValue>| {
            line_at(text, key.span().start)..=line_at(text, value.span().end.saturating_sub(1))
        };
        // Below a heading each has a line of its own.
        let is_inline = text[value.span()].starts_with('{');
        if let Some(table) = value.get_ref().as_table().filter(|_| !is_inline) {
            let line = line_at(text, key.span().start);
            self.usual.push(line..=line);
            self.usual.extend(table.iter().map(|(k, v)| lines(k, v)));
        } else {
            self.usual.push(lines(key, value));
        }
    }

    fn take(&mut self, key: &Spanned<DeString>, value: &Spanned<DeValue>) -> Result<(), Fault> {
        let name: &str = key.get_ref();
        let done = match name {
            "order" => return self.take_order(value),
            "folder_level" => return self.take_folders(key, value),
            "shares" => return self.take_shares(key, value),
            "gpu_mem_limit" => self.take_gpu_mem_limit(key, value.get_ref()),
            _ => set(&mut self.loaded.rules, name, value.get_ref(), self.machine),
        };
        done.map_err(|wrong| self.fault(key, format!("`{name}` {wrong}")))
    }

    fn take_order(&mut self, value: &Spanned<DeValue>) -> Result<(), Fault> {
        let Some(items) = value.get_ref().as_array() else {
            return Err(self.fault(value, NOT_AN_ORDER));
        };
        let mut names = Vec::new();
        let mut order = Vec::new();
        for item in items.iter() {
            let name = self.new_name(item, &names)?;
            names.push(name);
            match RULES.iter().find(|(known, _)| *known == name) {
                Some(rule) => order.push(*rule),
                None => self.miss_rule(item, name)?,
            }
        }
        if self.unknown_rule.is_some() {
            return Ok(());
        }
        if let Some(why) = why_levels_are_idle(&order) {
            let message = format!(
                "with this `order` the level of a job has no effect on who goes first, because {why}. Who is stopped first still depends on it"
            );
            self.hint(value, &message);
        }
        self.loaded.rules.order = order;
        Ok(())
    }

    fn new_name<'v>(&self, item: &'v Spanned<DeValue>, names: &[&str]) -> Result<&'v str, Fault> {
        match item.get_ref().as_str() {
            Some(name) if names.contains(&name) => {
                Err(self.fault(item, format!("`order` has \"{name}\" twice")))
            }
            Some(name) => Ok(name),
            None => Err(self.fault(item, NOT_AN_ORDER)),
        }
    }

    /// An older version may have been put back, one without this rule.
    fn miss_rule(&mut self, item: &Spanned<DeValue>, name: &str) -> Result<(), Fault> {
        let known = RULES.map(|(known, _)| format!("\"{known}\"")).join(", ");
        let message = format!("`order` has \"{name}\", but there are only {known}");
        let fault = self.fault(item, message);
        if !self.in_use {
            return Err(fault);
        }
        self.unknown_rule.get_or_insert(fault.to_string());
        Ok(())
    }

    fn take_folders(
        &mut self,
        key: &Spanned<DeString>,
        value: &Spanned<DeValue>,
    ) -> Result<(), Fault> {
        let Some(table) = value.get_ref().as_table() else {
            let wanted = "must be a table with lines such as \"/Users/me/website\" = \"raise\"";
            return Err(self.fault(key, format!("`folder_level` {wanted}")));
        };
        for (path, value) in from_top_to_bottom(table) {
            let name: &str = path.get_ref();
            let shift = shift(name, value.get_ref()).map_err(|wrong| self.fault(path, wrong))?;
            let (real, is_there) = self.look_up(Path::new(name));
            if !is_there {
                let message = format!("the folder `{name}` cannot be found at the moment");
                self.hint(path, &message);
            }
            let real = real.to_string_lossy().into_owned();
            let folders = &mut self.loaded.rules.folder_level;
            if folders.iter().any(|(other, _)| *other == real) {
                let message = format!("`{name}` is the same folder as one above, `{real}`");
                return Err(self.fault(path, message));
            }
            folders.push((real, shift));
        }
        Ok(())
    }

    fn take_shares(
        &mut self,
        key: &Spanned<DeString>,
        value: &Spanned<DeValue>,
    ) -> Result<(), Fault> {
        let Some(table) = value.get_ref().as_table() else {
            let wanted = "must be a table with lines such as license = 2";
            return Err(self.fault(key, format!("`shares` {wanted}")));
        };
        for (name, value) in from_top_to_bottom(table) {
            let kind: &str = name.get_ref();
            let wrong = |why: String| {
                format!("`{kind}` below [shares] {why}. Other keys belong above [shares]")
            };
            shares::check_name(kind).map_err(|why| self.fault(name, wrong(why)))?;
            let total = count(value.get_ref(), 1, shares::MOST);
            let total = total.map_err(|why| self.fault(name, wrong(why)))?;
            let line = line_at(self.text, name.span().start);
            self.lines.insert(format!("shares.{kind}"), line);
            let shares = &mut self.loaded.rules.shares;
            shares.insert(kind.to_owned(), total);
            if shares.len() > shares::MOST_KINDS + 1 {
                let message = format!(
                    "there can be at most {} shares besides `gpu`",
                    shares::MOST_KINDS
                );
                return Err(self.fault(name, message));
            }
        }
        Ok(())
    }

    /// The folder with all links followed, and whether it is there.
    fn look_up(&mut self, path: &Path) -> (PathBuf, bool) {
        let as_written = path.to_owned();
        let Some(patience) = self.patience else {
            return (as_written, false);
        };
        let begin = Instant::now();
        let found = in_time(patience, move || {
            let real = real_path(&as_written);
            let is_there = real.is_dir();
            (real, is_there)
        });
        self.patience = Some(patience.saturating_sub(begin.elapsed()));
        found.unwrap_or_else(|| (path.to_owned(), false))
    }

    fn take_gpu_mem_limit(
        &mut self,
        key: &Spanned<DeString>,
        value: &DeValue,
    ) -> Result<(), String> {
        if is_auto(value) {
            return Ok(());
        }
        if let Some((_, "%")) = value.as_str().and_then(split) {
            let share = whole_percent(value, 1, 100)?;
            self.loaded.rules.gpu_mem_percent = share;
            if share > 90 {
                self.hint(key, NEARLY_ALL);
            }
            return Ok(());
        }
        let mut mb = size(value, GB, self.machine.total_mb)
            .map_err(|wrong| format!("{wrong}, a share such as \"80%\", or \"auto\""))?;
        match self.machine.gpu_limit_mb {
            None => self.hint(
                key,
                "`gpu_mem_limit` could not be checked, because it is not known how much macOS lets the GPU use",
            ),
            Some(most) if mb > most => {
                let message = format!(
                    "must not be more than macOS lets the GPU use, which is {}",
                    show_mb(most)
                );
                if !self.in_use {
                    return Err(message);
                }
                // An update of macOS may allow less than the one before.
                mb = most;
                self.hint(key, &format!("`gpu_mem_limit` {message}. That is used instead"));
            }
            Some(most) if mb > percent(most, 90.0) => self.hint(key, NEARLY_ALL),
            Some(_) => {}
        }
        self.loaded.rules.gpu_mem_limit_mb = Some(mb);
        Ok(())
    }

    /// Numbers that are right by themselves, but not together. If neither of
    /// two is in the file, nobody has chosen them, and there is nothing to say.
    fn compare(&mut self) -> Result<(), Fault> {
        let (reserve, danger_line) = {
            let r = &self.loaded.rules;
            (r.reserve_mb, r.danger_line_mb)
        };
        if let Some(line) = self.later_line("reserve", "danger_line") {
            if reserve < danger_line {
                let (reserve, danger_line) = (show_mb(reserve), show_mb(danger_line));
                return Err(Fault {
                    line: Some(line),
                    message: format!(
                        "`reserve` ({reserve}) must not be less than `danger_line` ({danger_line})"
                    ),
                });
            }
            if reserve == danger_line {
                self.hint_for_line(
                    line,
                    "`reserve` and `danger_line` are the same, so they have not been adjusted to this machine yet. The reserve should be the larger one",
                );
            }
        }
        let gpu = shares::GPU;
        let total = self.loaded.rules.shares.get(gpu).copied().unwrap_or(0);
        let usual = self.loaded.rules.gpu_share_default;
        if usual > total
            && let Some(line) = self.later_line("gpu_share_default", "shares.gpu")
        {
            return Err(Fault {
                line: Some(line),
                message: format!(
                    "`gpu_share_default` ({usual}) must not be more than `gpu` below [shares] ({total})"
                ),
            });
        }
        self.mind_the_risks();
        for (one, other) in upside_down(&self.loaded.rules) {
            if let Some(line) = self.later_line(one, other) {
                let message = format!("`{one}` should not be more than `{other}`");
                self.hint_for_line(line, &message);
            }
        }
        Ok(())
    }

    /// Allowed, but others have had bad luck with it.
    fn mind_the_risks(&mut self) {
        let r = &self.loaded.rules;
        let slots = r.gpu_slots.filter(|&slots| slots > gpu::MOST);
        let slots = slots.map(|slots| {
            format!(
                "`gpu_slots` is {slots}. With more than {} jobs on the GPU at once some machines have restarted by themselves",
                gpu::MOST
            )
        });
        let reserve = (r.reserve_mb < percent(r.total_mb, 10.0)).then(|| {
            "`reserve` is less than 10% of the memory. That may not be enough for macOS and your other programs".to_owned()
        });
        for (key, hint) in [("reserve", reserve), ("gpu_slots", slots)] {
            if let (Some(&line), Some(hint)) = (self.lines.get(key), hint) {
                self.hint_for_line(line, &hint);
            }
        }
    }

    fn later_line(&self, one: &str, other: &str) -> Option<usize> {
        self.lines.get(one).max(self.lines.get(other)).copied()
    }

    fn fault<T>(&self, at: &Spanned<T>, message: impl Into<String>) -> Fault {
        Fault {
            line: Some(line_at(self.text, at.span().start)),
            message: message.into(),
        }
    }

    fn hint<T>(&mut self, at: &Spanned<T>, message: &str) {
        let line = line_at(self.text, at.span().start);
        self.hint_for_line(line, message);
    }

    fn hint_for_line(&mut self, line: usize, message: &str) {
        self.loaded.hints.push(format!("line {line}: {message}"));
    }
}

const NOT_AN_ORDER: &str = "`order` must be a list such as [\"level\", \"turns\"]";

/// Pairs of keys where the first has a larger value than the second, although
/// that makes little sense. For example, a job that gets more time to finish
/// than others wait for it makes them stop a second one too early.
fn upside_down(r: &Rules) -> Vec<(&'static str, &'static str)> {
    let grace = u64::from(r.stop_grace_secs) * SECOND;
    let grace_critical = u64::from(r.stop_grace_critical_secs) * SECOND;
    let (yellow, red) = (r.page_rate_yellow, r.page_rate_red);
    let (stuck, stuck_critical) = (r.stuck_after_ms, r.stuck_after_critical_ms);
    let mut pairs = Vec::new();
    let mut check = |one, small: u64, other, large: u64| {
        if small > large {
            pairs.push((one, other));
        }
    };
    check("page_rate_yellow", yellow, "page_rate_red", red);
    check("stop_grace_critical", grace_critical, "stop_grace", grace);
    check("stop_grace", grace, "stuck_after", stuck);
    check(
        "stop_grace_critical",
        grace_critical,
        "stuck_after_critical",
        stuck_critical,
    );
    check("stuck_after_critical", stuck_critical, "stuck_after", stuck);
    check(
        "calm_before_rerun",
        r.calm_ms,
        "calm_before_rerun_second",
        r.calm_second_ms,
    );
    check("log_max", r.log_max_mb, "log_total", r.log_total_mb);
    let keep_ms = u64::from(r.keep_days) * DAY;
    check("log_keep", r.log_keep_ms, "keep_days", keep_ms);
    pairs
}

/// Whether the level of a job has any say in who goes first, and if not, why.
pub fn why_levels_are_idle(order: &[(&'static str, Rule)]) -> Option<&'static str> {
    let place = |name| order.iter().position(|(known, _)| *known == name);
    match (place("level"), place("turns")) {
        (None, _) => Some("\"level\" is not in it"),
        (Some(level), Some(turns)) if turns < level => Some("no two turns are the same"),
        _ => None,
    }
}

/// What a line below `[folder_level]` says about its folder.
fn shift(folder: &str, value: &DeValue) -> Result<Shift, String> {
    if !folder.starts_with('/') {
        return Err(format!(
            "`{folder}` below [folder_level] is not a whole path that starts with `/`. Other keys belong above [folder_level]"
        ));
    }
    let mut parts = Path::new(folder).components();
    if parts.any(|part| part == Component::ParentDir) {
        return Err(format!("write the folder `{folder}` without `..`"));
    }
    match value.as_str() {
        Some("raise") => Ok(Shift::Raise),
        Some("lower") => Ok(Shift::Lower),
        _ => Err(format!(
            "the folder `{folder}` must be \"raise\" or \"lower\""
        )),
    }
}

/// All keys that take one number or word. What is wrong is said without the
/// name of the key.
fn set(r: &mut Rules, key: &str, value: &DeValue, machine: &Machine) -> Result<(), String> {
    let (memory, disk) = (machine.total_mb, machine.disk_mb);
    match key {
        "reserve" => r.reserve_mb = share(value, memory)?,
        "danger_line" => r.danger_line_mb = share(value, memory)?,
        "page_rate_yellow" => r.page_rate_yellow = count(value, 1_000, 1_000_000)?.into(),
        "page_rate_red" => r.page_rate_red = count(value, 1_000, 1_000_000)?.into(),
        "swap_growth" => r.swap_growth_mb = size(value, 128, 32 * GB)?,
        // If two readings are more than five seconds apart, the earlier ones
        // are thrown away. A busy machine is late, so stay well below that:
        // otherwise memory would never be seen to run out.
        "check_every" => r.check_every_ms = time(value, 500, 2 * SECOND)?,

        "start_timeout" => r.start_timeout_ms = time(value, 5 * SECOND, 10 * MINUTE)?,
        "max_start_failures" => r.max_start_failures = count(value, 1, 100)?,
        "stop_grace" => r.stop_grace_secs = whole(value, SECOND, 1, 300)?,
        "stop_grace_critical" => r.stop_grace_critical_secs = whole(value, SECOND, 1, 300)?,
        "settle" => r.settle_ms = time(value, SECOND, 5 * MINUTE)?,
        "stuck_after" => r.stuck_after_ms = time(value, 5 * SECOND, 10 * MINUTE)?,
        "stuck_after_critical" => {
            r.stuck_after_critical_ms = time(value, SECOND, 10 * MINUTE)?;
        }
        "leftover_wait" => r.leftover_wait_ms = time(value, SECOND, HOUR)?,
        "calm_before_rerun" => r.calm_ms = time(value, 5 * SECOND, DAY)?,
        "calm_before_rerun_second" => r.calm_second_ms = time(value, 5 * SECOND, DAY)?,
        "max_memory_stops" => r.max_memory_stops = count(value, 1, 100)?,
        "max_interruptions" => r.max_interruptions = count(value, 1, 100)?,
        "over_request" => r.over_request_percent = whole_percent(value, 0, 500)?,
        "ledger_wait" => r.ledger_wait_ms = time(value, 100, 30 * SECOND)?,

        "big_job_wait" => r.big_job_wait_ms = time(value, SECOND, 7 * DAY)?,
        "big_job_passes" => r.big_job_passes = count(value, 1, 1_000)?,

        "gpu_slots" if is_auto(value) => r.gpu_slots = None,
        "gpu_slots" => r.gpu_slots = Some(count(value, 1, 16).map_err(or_auto)?),
        "gpu_share_default" => r.gpu_share_default = count(value, 1, shares::MOST)?,
        "gpu_auto_stop" => {
            r.gpu_auto_stop = value.as_bool().ok_or("must be true or false")?;
        }
        "gpu_leak_alarm" => r.gpu_leak_mb = size(value, 128, memory)?,
        "gpu_leak_alarm_after" => r.gpu_leak_after_ms = time(value, MINUTE, DAY)?,
        "gpu_crash_hold" => r.gpu_crash_hold = count(value, 1, 100)?,

        "long_run_alarm" => r.long_run_ms = time(value, MINUTE, 365 * DAY)?,
        "disk_min" if is_auto(value) => {}
        "disk_min" if percent(disk, 90.0) < GB => {
            return Err("can only be \"auto\" on such a small disk".into());
        }
        "disk_min" => r.disk_min_mb = size(value, GB, percent(disk, 90.0)).map_err(or_auto)?,
        "log_max" => r.log_max_mb = size(value, 1, disk)?,
        "log_total" => r.log_total_mb = size(value, 100, disk)?,
        "log_keep" => r.log_keep_ms = time(value, MINUTE, 3_650 * DAY)?,
        "keep_days" if value.is_integer() => r.keep_days = count(value, 1, 3_650)?,
        "keep_days" => {
            let days = whole(value, DAY, 1, 3_650);
            r.keep_days = days.map_err(|wrong| format!("{wrong}, or a whole number of days"))?;
        }
        "max_unfinished" => r.max_unfinished = count(value, 1, 100_000)?,
        _ => return Err("is not a key that exists".into()),
    }
    Ok(())
}

/// What counts, by the names of the keys and in their order in [`TEMPLATE`]:
/// [`set`] the other way round. Each value is as it can stand in the file.
pub fn values(r: &Rules) -> Vec<(String, Value)> {
    let mb = size_value;
    let ms = |ms: u64| Value::from(show_ms(ms));
    let secs = |secs: u32| ms(u64::from(secs) * SECOND);
    let share = |percent: u64| Value::from(format!("{percent}%"));
    let order: Vec<_> = r.order.iter().map(|(name, _)| *name).collect();
    let gpu_mem_limit = match (r.gpu_mem_limit_mb, r.gpu_mem_percent) {
        (Some(limit), _) => mb(limit),
        (None, GPU_MEM_PERCENT) => AUTO.into(),
        (None, other) => share(other),
    };
    let folders = r.folder_level.iter().map(|(folder, shift)| {
        let word = match shift {
            Shift::Raise => "raise",
            Shift::Lower => "lower",
        };
        (folder.clone(), word.into())
    });
    let named = [
        ("reserve", mb(r.reserve_mb)),
        ("danger_line", mb(r.danger_line_mb)),
        ("page_rate_yellow", r.page_rate_yellow.into()),
        ("page_rate_red", r.page_rate_red.into()),
        ("swap_growth", mb(r.swap_growth_mb)),
        ("check_every", ms(r.check_every_ms)),
        ("start_timeout", ms(r.start_timeout_ms)),
        ("max_start_failures", r.max_start_failures.into()),
        ("stop_grace", secs(r.stop_grace_secs)),
        ("stop_grace_critical", secs(r.stop_grace_critical_secs)),
        ("settle", ms(r.settle_ms)),
        ("stuck_after", ms(r.stuck_after_ms)),
        ("stuck_after_critical", ms(r.stuck_after_critical_ms)),
        ("leftover_wait", ms(r.leftover_wait_ms)),
        ("calm_before_rerun", ms(r.calm_ms)),
        ("calm_before_rerun_second", ms(r.calm_second_ms)),
        ("max_memory_stops", r.max_memory_stops.into()),
        ("max_interruptions", r.max_interruptions.into()),
        ("over_request", share(r.over_request_percent)),
        ("ledger_wait", ms(r.ledger_wait_ms)),
        ("order", order.into()),
        ("big_job_wait", ms(r.big_job_wait_ms)),
        ("big_job_passes", r.big_job_passes.into()),
        ("gpu_slots", r.gpu_slots.map_or(AUTO.into(), Value::from)),
        ("gpu_share_default", r.gpu_share_default.into()),
        ("gpu_mem_limit", gpu_mem_limit),
        ("gpu_auto_stop", r.gpu_auto_stop.into()),
        ("gpu_leak_alarm", mb(r.gpu_leak_mb)),
        ("gpu_leak_alarm_after", ms(r.gpu_leak_after_ms)),
        ("gpu_crash_hold", r.gpu_crash_hold.into()),
        ("long_run_alarm", ms(r.long_run_ms)),
        ("disk_min", mb(r.disk_min_mb)),
        ("log_max", mb(r.log_max_mb)),
        ("log_keep", ms(r.log_keep_ms)),
        ("log_total", mb(r.log_total_mb)),
        ("keep_days", r.keep_days.into()),
        ("max_unfinished", r.max_unfinished.into()),
        ("folder_level", Value::Object(folders.collect())),
    ];
    let shares = r.shares.iter();
    let shares = shares.map(|(kind, total)| (format!("shares.{kind}"), (*total).into()));
    let named = named.map(|(name, value)| (name.to_owned(), value));
    named.into_iter().chain(shares).collect()
}

/// A size as [`values`] has it.
pub fn size_value(mb: u64) -> Value {
    show_mb(mb).into()
}

const AUTO: &str = "auto";

fn is_auto(value: &DeValue) -> bool {
    value.as_str() == Some(AUTO)
}

fn or_auto(wrong: String) -> String {
    format!("{wrong}, or \"auto\"")
}

fn count(value: &DeValue, from: u32, to: u32) -> Result<u32, String> {
    let number = value.as_integer().and_then(|_| plain(value));
    let number = number.ok_or("must be a whole number, without quotes")?;
    let show = |n: u64| n.to_string();
    let number = within(number, from.into(), to.into(), show)?;
    Ok(u32::try_from(number).expect("the range is one of u32"))
}

/// A size in MB. A number without a unit means GB.
fn size(value: &DeValue, from_mb: u64, to_mb: u64) -> Result<u64, String> {
    let mb = in_mb(value).ok_or("must be a size such as \"10 GB\" or \"512 MB\"")?;
    within(mb, from_mb, to_mb, show_mb)
}

/// A size in MB, or a share of the memory.
fn share(value: &DeValue, total_mb: u64) -> Result<u64, String> {
    let mb = match value.as_str().and_then(split) {
        Some((share, "%")) => Some(percent(total_mb, share) as f64),
        _ => in_mb(value),
    };
    let mb = mb.ok_or("must be a size such as \"10 GB\" or a share such as \"15%\"")?;
    within(mb, 512, percent(total_mb, 90.0), show_mb)
        .map_err(|wrong| format!("{wrong} (90% of the memory)"))
}

fn in_mb(value: &DeValue) -> Option<f64> {
    match value.as_str() {
        Some(text) => size_mb(text, false),
        None => Some(plain(value)? * GB as f64),
    }
}

/// A size such as "10 GB". `bare`: also "10", which means GB.
pub fn size_mb(text: &str, bare: bool) -> Option<f64> {
    let (number, unit) = split(text)?;
    let mb = match unit.to_ascii_uppercase().as_str() {
        "" if bare => GB,
        "MB" => 1,
        "GB" => GB,
        "TB" => GB * GB,
        _ => return None,
    };
    Some(number * mb as f64)
}

/// A time such as "90s" or "2h".
pub fn time_ms(text: &str) -> Option<f64> {
    let (number, unit) = split(text)?;
    let ms = match unit {
        "ms" => 1,
        "s" => SECOND,
        "m" => MINUTE,
        "h" => HOUR,
        "d" => DAY,
        _ => return None,
    };
    Some(number * ms as f64)
}

/// A size that a job may have, in whole MB.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn whole_mb(mb: f64) -> Option<u64> {
    (mb > 0.0 && mb < 1e9).then(|| mb.ceil() as u64)
}

/// After how many seconds to remind somebody of a job.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn remind_secs(text: &str) -> Option<u64> {
    let ms = time_ms(text).filter(|ms| (1e3..1e12).contains(ms))?;
    Some((ms / 1e3).ceil() as u64)
}

/// A time in milliseconds. It needs a unit: seconds, minutes and days are all
/// used in this file, so a bare number could mean any of them.
fn time(value: &DeValue, from_ms: u64, to_ms: u64) -> Result<u64, String> {
    let ms = value.as_str().and_then(time_ms);
    let ms = ms.ok_or("must be a time such as \"500ms\", \"90s\", \"15m\", \"2h\" or \"30d\"")?;
    within(ms, from_ms, to_ms, show_ms)
}

/// A time that is counted in whole seconds or whole days.
fn whole(value: &DeValue, unit_ms: u64, from: u32, to: u32) -> Result<u32, String> {
    let ms = time(value, u64::from(from) * unit_ms, u64::from(to) * unit_ms)?;
    if !ms.is_multiple_of(unit_ms) {
        return Err(format!("must be a multiple of {}", show_ms(unit_ms)));
    }
    Ok(u32::try_from(ms / unit_ms).expect("the range is one of u32"))
}

fn whole_percent(value: &DeValue, from: u64, to: u64) -> Result<u64, String> {
    match value.as_str().and_then(split) {
        Some((share, "%")) if share.fract() == 0.0 => {
            within(share, from, to, |share| format!("{share}%"))
        }
        _ => Err("must be a whole share such as \"25%\"".into()),
    }
}

/// Only what lies in the range gets through. No comparison is true for "not a
/// number", so that never does.
fn within(number: f64, from: u64, to: u64, show: fn(u64) -> String) -> Result<u64, String> {
    let number = number.round();
    if number >= from as f64 && number <= to as f64 {
        Ok(number as u64)
    } else {
        Err(format!("must be from {} to {}", show(from), show(to)))
    }
}

fn plain(value: &DeValue) -> Option<f64> {
    match value {
        // Too long for 128 bits is outside of every range.
        DeValue::Integer(n) => Some(
            i128::from_str_radix(n.as_str(), n.radix())
                .map_or(f64::INFINITY, |number| number as f64),
        ),
        DeValue::Float(n) => n.as_str().parse().ok(),
        _ => None,
    }
}

/// A number and its unit. Only digits, a dot and a minus belong to the number,
/// so words that Rust takes for numbers, such as "inf", are units nobody knows.
fn split(text: &str) -> Option<(f64, &str)> {
    let text = text.trim();
    let end = text.find(|c: char| !c.is_ascii_digit() && c != '.' && c != '-');
    let (number, unit) = text.split_at(end.unwrap_or(text.len()));
    Some((number.parse().ok()?, unit.trim_start()))
}

fn show_mb(mb: u64) -> String {
    if mb >= GB && mb.is_multiple_of(GB) {
        format!("{} GB", mb / GB)
    } else {
        format!("{mb} MB")
    }
}

fn show_ms(ms: u64) -> String {
    let units = [(DAY, "d"), (HOUR, "h"), (MINUTE, "m"), (SECOND, "s")];
    let fits = units
        .iter()
        .find(|(unit, _)| ms >= *unit && ms.is_multiple_of(*unit));
    fits.map_or(format!("{ms}ms"), |(unit, name)| {
        format!("{}{name}", ms / unit)
    })
}

/// Links resolved, as far as the path exists. The rest is kept as it is
/// written: the folder may be created later.
/// Asking about a folder on a drive that is gone can take for ever, and then
/// nobody would look after the jobs meanwhile. `None` if it takes too long.
fn in_time<T: Send + 'static>(
    limit: Duration,
    ask: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tell, answer) = channel();
    let asking = std::thread::Builder::new().spawn(move || {
        let _ = tell.send(ask());
    });
    asking.ok()?;
    answer.recv_timeout(limit).ok()
}

fn real_path(path: &Path) -> PathBuf {
    for outer in path.ancestors() {
        if let (Ok(real), Ok(rest)) = (outer.canonicalize(), path.strip_prefix(outer)) {
            // Unlike `join`, this adds no slash if there is no rest.
            return real.components().chain(rest.components()).collect();
        }
    }
    path.to_owned()
}

/// So that the first line that is wrong is the one that gets named. The table
/// itself is sorted by name.
fn from_top_to_bottom<'t, 'i>(
    table: &'t DeTable<'i>,
) -> Vec<(&'t Spanned<DeString<'i>>, &'t Spanned<DeValue<'i>>)> {
    let mut entries: Vec<_> = table.iter().collect();
    entries.sort_by_key(|(key, _)| key.span().start);
    entries
}

/// Something missing at the very end is reported for the last line, not for
/// the empty one behind it.
fn line_at(text: &str, at: usize) -> usize {
    let before = &text.as_bytes()[..at.min(text.len().saturating_sub(1))];
    1 + before.iter().filter(|&&byte| byte == b'\n').count()
}

fn not_toml(text: &str, error: &toml::de::Error) -> Fault {
    let span = error.span();
    let line = span.as_ref().map(|span| line_at(text, span.start));
    let what = span.and_then(|span| text.get(span)?.lines().next());
    let mut message = error.message().to_owned();
    if let Some(what) = what.filter(|what| !what.is_empty()) {
        message = format!("{message}: `{what}`");
    }
    Fault { line, message }
}
