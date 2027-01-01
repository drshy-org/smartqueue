//! The comments in the file with the settings name every setting with its first
//! value and what it does. An update brings other first values and new settings,
//! so `setup` renews the comments.
//!
//! What somebody has written there is theirs, and so is a comment that they have
//! changed. Only a line that is letter by letter as an earlier version has left it
//! counts as ours. If it is not clear, the line stays.

use std::ops::Range;

use crate::config::{self, Machine, NEW, TEMPLATE};

/// Lines of earlier versions that have another text now, each with the setting
/// that it is about. Whoever changes `TEMPLATE` after a version has been given
/// away adds the former lines here.
const FORMER: [(&str, &str); 8] = [
    (
        "big_job_wait",
        "# When a big job has waited this long for memory, memory is kept free for it.",
    ),
    (
        "big_job_passes",
        "# The same, when so many later jobs have been started before it.",
    ),
    (
        "gpu_slots",
        "# So many GPU jobs run at the same time. \"auto\" begins with 2 and goes up to 4 if there is no trouble.",
    ),
    (
        "gpu_mem_limit",
        "# GPU jobs that run at the same time get this much memory together. \"auto\" is 80% of what macOS lets the GPU use.",
    ),
    ("log_max", "#log_max = \"100 MB\""),
    (
        "log_total",
        "# When all logs together take more than this, the oldest are deleted.",
    ),
    ("log_total", "#log_total = \"20 GB\""),
    (
        "keep_days",
        "# So many days after its end, a job is deleted with everything that belongs to it.",
    ),
];

/// One setting in the template.
struct Part {
    key: &'static str,
    /// From the end of the one before, so with the heading if it is the first
    /// below it. A table goes on to the end of its section.
    lines: Range<usize>,
    /// Where the key stands. The line before explains it.
    at: usize,
}

struct Template {
    lines: Vec<&'static str>,
    parts: Vec<Part>,
}

impl Template {
    fn read() -> Self {
        let lines: Vec<_> = TEMPLATE.lines().collect();
        let mut parts: Vec<Part> = Vec::new();
        let mut from = 0;
        for (at, line) in lines.iter().enumerate() {
            let Some(key) = key_of(line).filter(|_| at >= from) else {
                continue;
            };
            let mut end = at + 1;
            if line.starts_with("#[") {
                end += lines[end..].iter().take_while(|l| !l.is_empty()).count();
            }
            parts.push(Part {
                key,
                lines: from..end,
                at,
            });
            from = end;
        }
        Template { lines, parts }
    }

    fn part(&self, key: &str) -> Option<&Part> {
        self.parts.iter().find(|part| part.key == key)
    }

    /// What stands in the place of this former line now.
    fn instead_of(&self, key: &str, former: &str) -> Option<&'static str> {
        let part = self.part(key)?;
        let is_key = key_of(former).is_some();
        Some(self.lines[if is_key { part.at } else { part.at - 1 }])
    }

    /// Is this what an earlier version, or this one, says about this setting?
    fn explains(&self, line: &str, part: &Part) -> bool {
        let is_former = |(key, former): &(&str, &str)| {
            *key == part.key && *former == line && key_of(former).is_none()
        };
        self.lines[part.at - 1] == line || FORMER.iter().any(is_former)
    }

    /// Has only this version an explanation like that? The values do not tell:
    /// somebody may have tried one that is usual now.
    fn alone_has(&self, line: &str) -> bool {
        let of_new = self.parts.iter().filter(|part| NEW.contains(&part.key));
        let mut of_new = of_new.map(|part| self.lines[part.at - 1]);
        let mut changed = FORMER
            .iter()
            .filter(|(_, former)| key_of(former).is_none())
            .filter_map(|(key, former)| self.instead_of(key, former));
        of_new.any(|new| new == line) || changed.any(|new| new == line)
    }
}

/// Of a line of the template. Prose has a space after the `#`.
fn key_of(line: &str) -> Option<&str> {
    let line = line.strip_prefix('#')?;
    let line = line.strip_prefix('[').unwrap_or(line);
    let is_key = line.starts_with(|c: char| c.is_ascii_lowercase());
    line.split([' ', ']']).next().filter(|_| is_key)
}

/// Whether this line sets this key, or did before somebody has put a `#` in
/// front of it.
fn is_about(line: &str, key: &str) -> bool {
    let line = line.trim_start_matches(|c: char| c == '#' || c.is_whitespace());
    let in_brackets = line.strip_prefix('[').map(str::trim_start);
    let rest = in_brackets.unwrap_or(line).strip_prefix(key);
    let next = rest.and_then(|rest| rest.trim_start().chars().next());
    match in_brackets {
        Some(_) => matches!(next, Some(']' | '.')),
        None => matches!(next, Some('=' | '.')),
    }
}

/// The text with the comments of this version, or `None` if it stays as it is.
/// The settings in it are the same afterwards.
pub fn renewed(text: &str, machine: &Machine) -> Option<String> {
    let before = config::read(text, machine)?;
    let template = Template::read();
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let bare = |at: usize| {
        let line: &str = lines[at];
        line.strip_suffix('\n').unwrap_or(line)
    };
    let all = 0..lines.len();

    let mut now: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    let mut is_former = false;
    for (key, former) in FORMER {
        let mut places = all.clone().filter(|&at| bare(at) == former);
        let (Some(at), None) = (places.next(), places.next()) else {
            continue;
        };
        // An explanation without its setting explains something else by now.
        let explains = key_of(former).is_none();
        if explains && !(at + 1 < lines.len() && is_about(lines[at + 1], key)) {
            continue;
        }
        if let Some(line) = template.instead_of(key, former) {
            now[at] = now[at].replacen(former, line, 1);
            is_former = true;
        }
    }

    // A file in which nothing is left of an earlier version may be a new one from
    // which somebody has taken out what is missing.
    let is_new = all.clone().any(|at| template.alone_has(bare(at)));
    let missing = template.parts.iter().enumerate().filter(|(_, part)| {
        let is_known = |line: &&str| is_about(line, part.key);
        let is_there = lines.iter().any(is_known) || before.keys.contains(part.key);
        NEW.contains(&part.key) && !is_there && is_former && !is_new
    });
    for (n, part) in missing {
        let Some(place) = place_of(n, &template, &lines) else {
            continue;
        };
        let with = |is_used: bool| {
            let mut last = now[place - 1].clone();
            if !last.ends_with('\n') {
                last.push('\n');
            }
            for at in part.lines.clone() {
                let line = template.lines[at];
                last.push_str(&line[usize::from(is_used && at == part.at)..]);
                last.push('\n');
            }
            last
        };
        // Whoever wants to use it takes away the `#`, and then this and nothing
        // else must happen.
        let mut used = now.clone();
        used[place - 1] = with(true);
        let used = config::read(&used.concat(), machine).map(|used| used.keys);
        let mut wanted = before.keys.clone();
        wanted.insert(part.key.to_owned());
        if used == Some(wanted) {
            now[place - 1] = with(false);
        }
    }

    let new = now.concat();
    let after = config::read(&new, machine)?;
    let is_same = after.keys == before.keys
        && config::what_counts(&after.rules) == config::what_counts(&before.rules);
    (new != text && is_same).then_some(new)
}

/// Before which line the setting with this number belongs, which the text does
/// not have. `None` if that is not clear: then it is left out, rather than put
/// between lines that somebody wants to have together.
fn place_of(n: usize, template: &Template, lines: &[&str]) -> Option<usize> {
    let bare = lines.iter().map(|line| line.trim_end_matches('\n'));
    let bare: Vec<&str> = bare.collect();
    let is_blank = |line: &str| line.trim().is_empty();
    let earlier = |part: &&Part| !NEW.contains(&part.key);
    let above = template.parts[..n].iter().rev().find(earlier)?;
    // A table ends only where the next one begins. So nothing but the end of the
    // file is certain to be behind everything else.
    if template.lines[template.parts[n].at].starts_with("#[") {
        bare.iter().find(|line| is_about(line, above.key))?;
        let last = bare.iter().rposition(|line| !is_blank(line));
        return last.map(|last| last + 1);
    }
    // The one above it with its explanation, and the one below it right after that:
    // only there has nobody put anything in between or somewhere else.
    let below = template.parts[n..].iter().find(earlier)?;
    let is_key = |line: &str| template.parts.iter().any(|part| is_about(line, part.key));
    let is_place = |at: usize| {
        let of_below = |line: &str| template.explains(line, below);
        template.explains(bare[at], above)
            && bare
                .get(at + 1)
                .is_some_and(|line| is_about(line, above.key))
            && match (bare.get(at + 2), bare.get(at + 3)) {
                (None, _) => true,
                (Some(next), _) if is_blank(next) || of_below(next) => true,
                // Its explanation is no longer ours, but it is still where it was.
                (Some(next), Some(key)) => {
                    next.starts_with('#') && !is_key(next) && is_about(key, below.key)
                }
                _ => false,
            }
    };
    let mut places = (0..bare.len()).filter(|&at| is_place(at));
    places
        .next()
        .filter(|_| places.next().is_none())
        .map(|at| at + 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As an earlier version has left it.
    const OLDER: &str = include_str!("testdata/config-older.toml");
    const MACHINE: Machine = Machine {
        total_mb: 65_536,
        disk_mb: 1_000_000,
        gpu_limit_mb: None,
    };

    fn new(text: &str) -> String {
        let new = renewed(text, &MACHINE).unwrap_or_else(|| panic!("nothing happens to:\n{text}"));
        assert_eq!(renewed(&new, &MACHINE), None, "twice:\n{new}");
        new
    }

    /// If this fails because `TEMPLATE` has changed, `FORMER` lacks something.
    #[test]
    fn a_file_that_nobody_has_touched_becomes_the_new_one() {
        assert_eq!(new(OLDER), TEMPLATE);
        assert_eq!(renewed(TEMPLATE, &MACHINE), None);
        let template = Template::read();
        for (key, former) in FORMER {
            assert!(OLDER.lines().any(|line| line == former), "{former}");
            assert!(!template.lines.contains(&former), "{former}");
            assert!(template.instead_of(key, former).is_some(), "{former}");
        }
        let lines: Vec<_> = template.parts.iter().map(|part| part.lines.len()).collect();
        assert_eq!(lines.iter().sum::<usize>(), template.lines.len());
    }

    #[test]
    fn what_somebody_has_written_stays_where_it_is() {
        let mine = OLDER
            .replace("#log_max = \"100 MB\"", "log_max = \"200 MB\" # enough")
            .replace("#log_total = \"20 GB\"", "#log_total = \"30 GB\"")
            .replace("#keep_days = 30", "# Ann wants more.\n  keep_days = 60")
            .replace(
                "# When a big job has waited this long for memory, memory is kept free for it.",
                "# When a big job has waited this long, others wait.",
            );
        let mine = format!("# Our settings\n{mine}\n[folder_level]\n\"/work\" = \"raise\"");
        let wanted = TEMPLATE
            .replace("#log_max = \"50 MB\"", "log_max = \"200 MB\" # enough")
            .replace("#log_total = \"5 GB\"", "#log_total = \"30 GB\"")
            // What was between a line and its explanation has become part of it.
            .replace("#keep_days = 30", "# Ann wants more.\n  keep_days = 60")
            .replace(
                "# So many days after its end, a job is deleted with everything that is known about it.",
                "# So many days after its end, a job is deleted with everything that belongs to it.",
            )
            .replace(
                "# When a job has waited this long, what it needs is kept free for it until it starts: first its shares, then memory.",
                "# When a big job has waited this long, others wait.",
            )
            .replace(
                "\n\n\n# --- Shares",
                "\n\n[folder_level]\n\"/work\" = \"raise\"\n\n\n# --- Shares",
            );
        assert_eq!(new(&mine), format!("# Our settings\n{wanted}"));
    }

    /// They may have put it somewhere else, in another way, or below the old line.
    #[test]
    fn a_setting_that_is_there_already_is_not_added() {
        for (own, key) in [
            ("log_keep = \"7d\"\n", "log_keep"),
            ("# log_keep = \"7d\"\n", "log_keep"),
            ("\"log_keep\" = \"7d\"\n", "log_keep"),
            ("shares.license = 2\n", "shares"),
            ("[shares]\nlicense = 2\n", "shares"),
            ("[ shares ]\nlicense = 2\n", "shares"),
            ("shares = { license = 2 }\n", "shares"),
        ] {
            let new = new(&format!("{OLDER}{own}"));
            let template = Template::read();
            let part = template.part(key).unwrap();
            assert!(!new.contains(template.lines[part.at - 1]), "{own}");
            assert!(new.contains("#gpu_share_default = 50\n"), "{own}");
            assert!(new.contains(own));
        }
    }

    /// What the new settings stand between.
    fn around(text: &str, key: &str) -> (String, String) {
        let new = new(text);
        let lines: Vec<_> = new.lines().collect();
        let template = Template::read();
        let part = template.part(key).unwrap();
        let from = lines
            .iter()
            .position(|line| *line == template.lines[part.at - 1]);
        let from = from.unwrap_or_else(|| panic!("{key} is missing:\n{new}"));
        (lines[from - 1].into(), lines[from + 2].into())
    }

    /// They may have changed the lines above it and below it.
    #[test]
    fn a_new_setting_does_not_come_between_what_belongs_together() {
        let total = "# When all logs together take more than this, the oldest are deleted.";
        let limit = FORMER[3].1;
        let with = |old: &str, new: &str| OLDER.replacen(old, new, 1);
        let is = |text: &str, key: &str, above: &str, below: &str| {
            assert_eq!(around(text, key), (above.into(), below.into()), "{text}");
        };
        // An explanation that they have changed stays with its setting.
        let text = with(total, "# All logs together. Ann wants 30 GB.");
        let (max, keep) = (
            "#log_max = \"50 MB\"",
            "# All logs together. Ann wants 30 GB.",
        );
        is(&text, "log_keep", max, keep);
        let text = with(limit, &format!("{limit} "));
        is(
            &text,
            "gpu_share_default",
            "#gpu_slots = \"auto\"",
            &format!("{limit} "),
        );
        let text = with("#log_max = \"100 MB\"\n", "log_max = \"100 MB\" # Ann\n\n");
        is(&text, "log_keep", "log_max = \"100 MB\" # Ann", "");
        // What only looks like the setting does not count, nor does a block that
        // somebody has put somewhere else.
        let template = Template::read();
        let total_now = template.instead_of("log_total", total).unwrap();
        let own = "# Mine, since May:\nlog_max = \"200 MB\"\nlog_total = \"60 GB\"\n\n";
        let text = with("# --- Memory", &format!("{own}# --- Memory"));
        assert!(new(&text).contains(own));
        is(&text, "log_keep", max, total_now);
        let text =
            format!("{OLDER}\n[folder_level]\n\"/work\" = \"raise\"\n# log_max = \"9 MB\"\n");
        is(&text, "log_keep", max, total_now);
        // Somebody has tried what is usual now.
        let text = with("#log_max = \"100 MB\"", max);
        is(&text, "log_keep", max, total_now);

        // Nobody can tell what these belong to, so nothing comes near them.
        let left_out = |text: &str, key: &str| {
            let part = template.part(key).unwrap();
            let explanation = template.lines[part.at - 1];
            let new = new(text);
            assert!(
                !new.contains(explanation) && new.contains("#[shares]"),
                "{new}"
            );
        };
        let old = "#log_max = \"100 MB\"\n";
        for more in [
            "log_max = \"200 MB\"\n#log_max = \"100 MB\"\n",
            "log_max = \"200 MB\"\n# as it was:\n#log_max = \"100 MB\"\n",
            "#log_max = \"100 MB\"\nlog_max = \"200 MB\"\n",
            "#log_max = \"100 MB\"\n# Ann: 60 GB since May.\n",
            "log_max = \"200 MB\"\n# Ann, in May: more is too much.\n#\n# Ask her first.\n",
            "log_max = \"200 MB\"\nkeep_days = 60\n",
            "",
        ] {
            left_out(&with(old, more), "log_keep");
        }
        left_out(
            &with(total, "# All logs together.\n# Ann wants 30 GB."),
            "log_keep",
        );
        left_out(&with(&format!("{total}\n"), ""), "log_keep");
        let slots = "gpu_slots = 3\norder = [\n#\n  \"turns\",\n]";
        left_out(&with("#gpu_slots = \"auto\"", slots), "gpu_share_default");
    }

    /// Whatever stands above, nothing ends up below its heading by chance.
    #[test]
    fn a_new_table_comes_at_the_very_end() {
        let template = Template::read();
        let shares = &template.lines[template.part("shares").unwrap().lines.clone()];
        let shares = shares.join("\n");
        let header = "#[folder_level]\n# \"/Users/me/website\" = \"raise\"";
        for text in [
            OLDER.replace(header, "[folder_level]\n\"/work\" = \"raise\"") + "\"/old\" = \"lower\"",
            format!(
                "{OLDER}\n# This much memory stays free when a job is started, as a share of all memory or as a size.\nreserve = 12\n\n"
            ),
        ] {
            let new = new(&text);
            assert!(new.trim_end().ends_with(&shares), "{new}");
            assert!(new.contains(text.trim_end().lines().last().unwrap()));
        }
    }

    /// Below that it would explain something else, or nobody can tell whose it is.
    #[test]
    fn whatever_is_not_clear_stays() {
        let bad = |text: &str| assert_eq!(renewed(text, &MACHINE), None, "{text}");
        bad("");
        bad("log_max = \"100 MB\"\n");
        bad("# log_max = \"100 MB\"\n");
        bad(&OLDER.replace('\n', "\r\n"));
        bad(&format!("{OLDER}log_max = \n"));
        bad("#log_max = \"100 MB\"\n#log_max = \"100 MB\"\n");
        let alone = "# When all logs together take more than this, the oldest are deleted.\n";
        bad(alone);
        bad(&format!("{alone}reserve = 12\n"));
        // Somebody has taken it out of a new one.
        let without = TEMPLATE.replace("#log_keep = \"24h\"\n", "");
        bad(&without);
        let mixed = without.replace("#log_max = \"50 MB\"", "#log_max = \"100 MB\"");
        assert_eq!(new(&mixed), without);
        // Nobody knows where it should go.
        let short = "#log_total = \"20 GB\"\nreserve = 12";
        assert_eq!(new(short), "#log_total = \"5 GB\"\nreserve = 12");
    }

    /// Whatever people do to the file: what is theirs is there afterwards, in the
    /// same order, everything that is new comes from the template, and all settings
    /// are as before.
    #[test]
    fn nothing_that_people_do_gets_lost() {
        let theirs = [
            "# a note",
            "#",
            "",
            "   ",
            "\t# reserve = 3",
            "log_keep = \"3d\"",
            "gpu_share_default = 20",
            "keep_days = 7",
            "order = [",
            "  \"turns\",",
            "]",
            "#log_max = \"100 MB\" ",
            "log_max = \"100 MB\"",
            "#log_max = \"70 MB\"",
            "log_total = 9",
            "[folder_level]",
            "\"/work\" = \"lower\"",
            "[shares]",
            "license = 2",
            "gpu = 200",
            "# --- Shares ---",
            "gpu_mem_limit = \"\"\"",
            "\"\"\"",
        ];
        let mut state = 7_u64;
        let mut random = move |most: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            usize::try_from(state >> 33).unwrap() % most
        };
        let ours: Vec<&str> = OLDER.lines().chain(TEMPLATE.lines()).collect();
        let mut changed = 0;
        for _ in 0..1_500 {
            let mut lines: Vec<String> = OLDER.lines().map(str::to_owned).collect();
            for _ in 0..random(12) {
                let at = random(lines.len());
                match random(6) {
                    0 | 1 => lines.insert(at, theirs[random(theirs.len())].into()),
                    2 => drop(lines.remove(at)),
                    3 => lines[at] = lines[at].trim_start_matches('#').into(),
                    4 => {
                        let other = random(lines.len());
                        lines.swap(at, other);
                    }
                    _ => lines.insert(at, lines[random(lines.len())].clone()),
                }
            }
            let mut text = lines.join("\n");
            if random(3) > 0 {
                text.push('\n');
            }
            let Some(after) = renewed(&text, &MACHINE) else {
                continue;
            };
            changed += 1;
            assert_eq!(renewed(&after, &MACHINE), None, "{text}");
            let is_former = |line: &str| FORMER.iter().any(|(_, former)| *former == line);
            let mut rest = after.lines();
            for line in text.lines().filter(|line| !is_former(line)) {
                let found = rest.by_ref().find(|other| {
                    assert!(*other == line || ours.contains(other), "{other}\n{text}");
                    *other == line
                });
                assert!(found.is_some(), "{line}\n{text}");
            }
            for line in text.lines().filter(|line| !ours.contains(line)) {
                let count = |text: &str| text.lines().filter(|other| *other == line).count();
                assert_eq!(count(&text), count(&after), "{line}\n{text}");
            }
            let read = |text: &str| config::read(text, &MACHINE).unwrap();
            // Whoever wants to use what is new takes away one `#`, and nothing else
            // happens.
            for (comment, key) in [
                ("#log_keep = \"24h\"", "log_keep"),
                ("#gpu_share_default = 50", "gpu_share_default"),
                ("#[shares]", "shares"),
            ] {
                let is_new = !text.contains(comment) && after.contains(comment);
                if is_new && !read(&text).keys.contains(key) {
                    let mut keys = read(&text).keys;
                    keys.insert(key.into());
                    let used = after.replacen(comment, &comment[1..], 1);
                    let read = config::read(&used, &MACHINE);
                    let fault = config::parse(&used, &MACHINE).err();
                    let read = read.unwrap_or_else(|| panic!("{fault:?}: {comment}\n{used}"));
                    assert_eq!(read.keys, keys, "{used}");
                }
            }
            let (before, after) = (read(&text), read(&after));
            assert_eq!(before.keys, after.keys);
            assert_eq!(
                config::what_counts(&before.rules),
                config::what_counts(&after.rules)
            );
        }
        assert!(changed > 400, "{changed}");
    }
}
