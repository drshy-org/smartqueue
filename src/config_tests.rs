use std::collections::BTreeSet;
use std::io;

use crate::config::{
    Applied, Fault, Loaded, Machine, TEMPLATE, applied, changed, changes, defaults, parse, values,
    what_counts,
};
use crate::core::pressure::{Danger, Gauge, Reading};
use crate::core::rules::{Rules, Shift};
use crate::testing::TempDir;

/// 64 GB of memory and a disk of 1 TB.
const MACHINE: Machine = Machine {
    total_mb: 65_536,
    disk_mb: 1_000_000,
    gpu_limit_mb: Some(53_248),
};

fn good(text: &str) -> Loaded {
    parse(text, &MACHINE).unwrap_or_else(|fault| panic!("{text}\n{fault}"))
}

fn bad(text: &str) -> Fault {
    match parse(text, &MACHINE) {
        Ok(_) => panic!("this was accepted:\n{text}"),
        Err(fault) => fault,
    }
}

fn order(rules: &Rules) -> Vec<&'static str> {
    rules.order.iter().map(|(name, _)| *name).collect()
}

/// The template with every key in force, and without the prose.
fn everything_set() -> String {
    let keys = TEMPLATE.lines().filter_map(|line| line.strip_prefix('#'));
    let keys = keys.filter(|line| line.starts_with(|c: char| c == '[' || c.is_ascii_lowercase()));
    keys.map(|line| format!("{line}\n")).collect()
}

struct Key {
    name: &'static str,
    good: &'static [&'static str],
    /// What each of the good values makes of the first values.
    means: fn(&mut Rules),
    wrong_type: &'static str,
    out_of_range: &'static [&'static str],
}

#[rustfmt::skip]
const KEYS: &[Key] = &[
    Key { name: "reserve", good: &["20", "20.0", "\"20 GB\"", "\"20480mb\"", "\"31.25%\"", "0x14"],
        means: |r| r.reserve_mb = 20_480, wrong_type: "true",
        out_of_range: &["\"100%\"", "\"91%\"", "\"0%\"", "0", "\"511 MB\"", "\"64 GB\"", "\"1 TB\""] },
    Key { name: "danger_line", good: &["5", "\"5 GB\"", "\"5120 MB\"", "\"7.8125 %\""],
        means: |r| r.danger_line_mb = 5_120, wrong_type: "\"five\"",
        out_of_range: &["\"100%\"", "0", "\"-15%\""] },
    Key { name: "page_rate_yellow", good: &["20000", "20_000"],
        means: |r| r.page_rate_yellow = 20_000, wrong_type: "\"20000\"",
        out_of_range: &["0", "999", "1000001"] },
    Key { name: "page_rate_red", good: &["70000"],
        means: |r| r.page_rate_red = 70_000, wrong_type: "70000.0",
        out_of_range: &["0", "999", "1000001"] },
    Key { name: "swap_growth", good: &["2", "\"2 GB\"", "\"2048 MB\""],
        means: |r| r.swap_growth_mb = 2_048, wrong_type: "\"2 bananas\"",
        out_of_range: &["0", "\"127 MB\"", "33"] },
    Key { name: "check_every", good: &["\"500ms\"", "\"0.5s\"", "\" 500 ms \""],
        means: |r| r.check_every_ms = 500, wrong_type: "1",
        out_of_range: &["\"0s\"", "\"499ms\"", "\"3s\"", "\"1h\""] },
    Key { name: "start_timeout", good: &["\"60s\"", "\"1m\""],
        means: |r| r.start_timeout_ms = 60_000, wrong_type: "60",
        out_of_range: &["\"0s\"", "\"4s\"", "\"11m\""] },
    Key { name: "max_start_failures", good: &["1"],
        means: |r| r.max_start_failures = 1, wrong_type: "\"1\"",
        out_of_range: &["0", "101"] },
    Key { name: "stop_grace", good: &["\"20s\"", "\"20000ms\""],
        means: |r| r.stop_grace_secs = 20, wrong_type: "20",
        out_of_range: &["\"0s\"", "\"500ms\"", "\"301s\""] },
    Key { name: "stop_grace_critical", good: &["\"5s\""],
        means: |r| r.stop_grace_critical_secs = 5, wrong_type: "5",
        out_of_range: &["\"0s\"", "\"6m\""] },
    Key { name: "settle", good: &["\"15s\""],
        means: |r| r.settle_ms = 15_000, wrong_type: "\"15\"",
        out_of_range: &["\"0s\"", "\"6m\""] },
    Key { name: "stuck_after", good: &["\"2m\""],
        means: |r| r.stuck_after_ms = 120_000, wrong_type: "\"2 minutes\"",
        out_of_range: &["\"4s\"", "\"11m\""] },
    Key { name: "stuck_after_critical", good: &["\"20s\""],
        means: |r| r.stuck_after_critical_ms = 20_000, wrong_type: "false",
        out_of_range: &["\"0s\"", "\"11m\""] },
    Key { name: "leftover_wait", good: &["\"1m\""],
        means: |r| r.leftover_wait_ms = 60_000, wrong_type: "60",
        out_of_range: &["\"0s\"", "\"2h\""] },
    Key { name: "calm_before_rerun", good: &["\"1m\""],
        means: |r| r.calm_ms = 60_000, wrong_type: "\"\"",
        out_of_range: &["\"4s\"", "\"2d\""] },
    Key { name: "calm_before_rerun_second", good: &["\"0.5h\""],
        means: |r| r.calm_second_ms = 1_800_000, wrong_type: "0.5",
        out_of_range: &["\"0h\"", "\"25h\""] },
    Key { name: "max_memory_stops", good: &["5"],
        means: |r| r.max_memory_stops = 5, wrong_type: "\"5\"",
        out_of_range: &["0", "101", "-1"] },
    Key { name: "max_interruptions", good: &["5"],
        means: |r| r.max_interruptions = 5, wrong_type: "5.5",
        out_of_range: &["0", "101"] },
    Key { name: "over_request", good: &["\"50%\"", "\"50 %\""],
        means: |r| r.over_request_percent = 50, wrong_type: "50",
        out_of_range: &["\"-1%\"", "\"501%\""] },
    Key { name: "ledger_wait", good: &["\"1500ms\"", "\"1.5s\""],
        means: |r| r.ledger_wait_ms = 1_500, wrong_type: "1.5",
        out_of_range: &["\"0ms\"", "\"31s\""] },
    Key { name: "big_job_wait", good: &["\"2h\"", "\"120m\""],
        means: |r| r.big_job_wait_ms = 7_200_000, wrong_type: "\"2 H\"",
        out_of_range: &["\"0m\"", "\"8d\""] },
    Key { name: "big_job_passes", good: &["7"],
        means: |r| r.big_job_passes = 7, wrong_type: "\"seven\"",
        out_of_range: &["0", "1001"] },
    Key { name: "gpu_slots", good: &["3"],
        means: |r| r.gpu_slots = Some(3), wrong_type: "\"3\"",
        out_of_range: &["0", "17"] },
    Key { name: "gpu_share_default", good: &["30"],
        means: |r| r.gpu_share_default = 30, wrong_type: "\"30%\"",
        out_of_range: &["0", "1_000_001"] },
    Key { name: "gpu_mem_limit", good: &["30", "\"30 GB\""],
        means: |r| r.gpu_mem_limit_mb = Some(30_720), wrong_type: "[30]",
        out_of_range: &["0", "\"1023 MB\"", "53", "65", "\"0%\"", "\"101%\"", "\"80.5%\""] },
    Key { name: "gpu_auto_stop", good: &["true"],
        means: |r| r.gpu_auto_stop = true, wrong_type: "\"true\"",
        out_of_range: &["1"] },
    Key { name: "gpu_leak_alarm", good: &["6"],
        means: |r| r.gpu_leak_mb = 6_144, wrong_type: "[6]",
        out_of_range: &["0", "65"] },
    Key { name: "gpu_leak_alarm_after", good: &["\"20m\""],
        means: |r| r.gpu_leak_after_ms = 1_200_000, wrong_type: "20",
        out_of_range: &["\"59s\"", "\"2d\""] },
    Key { name: "gpu_crash_hold", good: &["3"],
        means: |r| r.gpu_crash_hold = 3, wrong_type: "\"3\"",
        out_of_range: &["0", "101"] },
    Key { name: "long_run_alarm", good: &["\"1d\"", "\"24h\""],
        means: |r| r.long_run_ms = 86_400_000, wrong_type: "2026-01-01",
        out_of_range: &["\"0h\"", "\"366d\""] },
    Key { name: "disk_min", good: &["60", "\"60 GB\""],
        means: |r| r.disk_min_mb = 61_440, wrong_type: "\"10%\"",
        out_of_range: &["0", "\"900 GB\""] },
    Key { name: "log_max", good: &["\"200 MB\""],
        means: |r| r.log_max_mb = 200, wrong_type: "\"200\"",
        out_of_range: &["0", "\"1 TB\""] },
    Key { name: "log_total", good: &["50"],
        means: |r| r.log_total_mb = 51_200, wrong_type: "\"50 G\"",
        out_of_range: &["0", "\"1 TB\""] },
    Key { name: "log_keep", good: &["\"6h\"", "\"360m\""],
        means: |r| r.log_keep_ms = 21_600_000, wrong_type: "6",
        out_of_range: &["\"59s\"", "\"3651d\""] },
    Key { name: "keep_days", good: &["7", "\"7d\"", "\"168h\""],
        means: |r| r.keep_days = 7, wrong_type: "7.0",
        out_of_range: &["0", "3651", "\"1h\"", "\"3651d\""] },
    Key { name: "max_unfinished", good: &["500"],
        means: |r| r.max_unfinished = 500, wrong_type: "\"500\"",
        out_of_range: &["0", "100001"] },
];

#[test]
fn the_template_changes_nothing_with_or_without_its_comments() {
    let small = Machine {
        total_mb: 8_192,
        disk_mb: 250_000,
        gpu_limit_mb: None,
    };
    for machine in [MACHINE, small] {
        let first = what_counts(&defaults(&machine));
        for text in ["", TEMPLATE] {
            let loaded = parse(text, &machine).unwrap();
            assert_eq!(what_counts(&loaded.rules), first);
            assert_eq!(loaded.hints, [""; 0], "nobody has chosen anything yet");
        }
        let loaded = parse(&everything_set(), &machine).unwrap();
        assert_eq!(what_counts(&loaded.rules), first);
    }
}

#[test]
fn the_template_explains_every_key_in_one_line() {
    let lines: Vec<_> = TEMPLATE.lines().collect();
    let mut names = BTreeSet::new();
    for (at, line) in lines.iter().enumerate() {
        let Some(key) = line
            .strip_prefix('#')
            .filter(|rest| rest.starts_with(|c: char| c == '[' || c.is_ascii_lowercase()))
        else {
            continue;
        };
        let name = key.split([' ', ']']).next().unwrap();
        assert!(names.insert(name.trim_start_matches('[')), "{name}");
        assert!(lines[at - 1].starts_with("# "), "{name} is explained");
        let before = lines[at - 2];
        assert!(before.is_empty() || !before.starts_with("# "), "{name}");
    }
    let tested = KEYS.iter().map(|key| key.name);
    let others = ["order", "folder_level", "shares", "gpu"];
    assert_eq!(names, tested.chain(others).collect());
}

#[test]
fn every_key_sets_its_own_number_and_no_other() {
    for key in KEYS {
        let mut wanted = defaults(&MACHINE);
        (key.means)(&mut wanted);
        assert_ne!(
            what_counts(&wanted),
            what_counts(&defaults(&MACHINE)),
            "{}",
            key.name
        );
        for value in key.good {
            let text = format!("{} = {value}", key.name);
            assert_eq!(
                what_counts(&good(&text).rules),
                what_counts(&wanted),
                "{text}"
            );
        }
    }
}

/// Written into a file, what is shown sets the same again.
#[test]
fn what_is_shown_is_what_counts() {
    let as_file = |rules: &Rules| -> String {
        let lines = values(rules).into_iter().flat_map(|(name, value)| {
            let folders = value.as_object().cloned();
            let folders = folders.map(|all| {
                let lines = all
                    .iter()
                    .map(|(folder, v)| format!("{name}.{folder:?} = {v}\n"));
                lines.collect::<Vec<_>>()
            });
            folders.unwrap_or_else(|| vec![format!("{name} = {value}\n")])
        });
        lines.collect()
    };
    let check = |rules: &Rules| {
        let text = as_file(rules);
        assert_eq!(
            what_counts(&good(&text).rules),
            what_counts(rules),
            "{text}"
        );
    };
    check(&defaults(&MACHINE));
    for key in KEYS {
        for value in key.good {
            check(&good(&format!("{} = {value}", key.name)).rules);
        }
    }
    check(&good("order = [\"turns\"]\ngpu_mem_limit = \"70%\"").rules);
    check(&good("[folder_level]\n\"/a b\" = \"raise\"\n\"/c\" = \"lower\"").rules);
    check(&good("[shares]\nlicense = 2\ngpu = 300").rules);
}

#[test]
fn every_setting_is_shown_with_the_value_that_the_file_explains() {
    let loaded = good(&everything_set());
    let shown = values(&loaded.rules);
    let keys: Vec<_> = TEMPLATE
        .lines()
        .filter_map(|line| line.strip_prefix('#'))
        .filter(|line| line.starts_with(|c: char| c == '[' || c.is_ascii_lowercase()))
        .map(|line| {
            line.trim_start_matches('[')
                .split([' ', ']'])
                .next()
                .unwrap()
        })
        .map(|key| if key == "gpu" { "shares.gpu" } else { key })
        .filter(|key| *key != "shares")
        .collect();
    let names: Vec<_> = shown.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, keys, "all of them, and in the same order");
    let first = values(&defaults(&MACHINE));
    assert_eq!(shown, first, "the template explains the first values");
    for name in &names {
        assert!(loaded.keys.contains(*name), "{name}");
    }
    let none = parse(TEMPLATE, &MACHINE).unwrap().keys;
    assert!(none.is_empty(), "{none:?}");
}

#[test]
fn whatever_no_key_can_be_is_refused_with_the_line() {
    let absurd = [
        "[]",
        "{}",
        "{ a = 1 }",
        "2026-01-01",
        "\"\"",
        "\"abc\"",
        "\"GB\"",
        "\"%\"",
        "\"-\"",
        "\"1.2.3 GB\"",
        "\"1e3 GB\"",
        "\"nan GB\"",
        "\"inf s\"",
        "\"infinity\"",
        "\"NaN%\"",
        "nan",
        "-nan",
        "inf",
        "-inf",
        "1e999",
        "-1e999",
        "-1",
        "-0.1",
        "\"-1 GB\"",
        "\"-1s\"",
        "9223372036854775807",
        "18446744073709551616",
        "-99999999999999999999",
        "999999999999999999999999999999999999999999999999999999999999",
        "\"999999999999999999999999999999999999999999 GB\"",
        "\"99999999999999999999999999999999999999999999d\"",
        "\"99999999999999999999999999999999999999999999%\"",
    ];
    for key in KEYS {
        let own = key.out_of_range.iter().chain([&key.wrong_type]);
        for value in own.chain(&absurd) {
            let text = format!("# one\n\n{} = {value}\n# four\n", key.name);
            let fault = bad(&text);
            assert_eq!(fault.line, Some(3), "{text}");
            let start = format!("`{}` must", key.name);
            assert!(fault.message.starts_with(&start), "{text}{fault}");
        }
        let long = format!("{} = \"{} GB\"", key.name, "9".repeat(5_000));
        assert_eq!(bad(&long).line, Some(1));
    }
}

#[test]
fn a_fault_says_what_would_be_right() {
    for (text, message) in [
        (
            "reserve = \"100%\"",
            "`reserve` must be from 512 MB to 58982 MB (90% of the memory)",
        ),
        (
            "check_every = \"1h\"",
            "`check_every` must be from 500ms to 2s",
        ),
        (
            "gpu_slots = 0",
            "`gpu_slots` must be from 1 to 16, or \"auto\"",
        ),
        (
            "gpu_mem_limit = 60",
            "`gpu_mem_limit` must not be more than macOS lets the GPU use, which is 52 GB",
        ),
        (
            "stop_grace = \"1500ms\"",
            "`stop_grace` must be a multiple of 1s",
        ),
        (
            "keep_days = \"36h\"",
            "`keep_days` must be a multiple of 1d, or a whole number of days",
        ),
        (
            "over_request = \"12.5%\"",
            "`over_request` must be a whole share such as \"25%\"",
        ),
        (
            "gpu_mem_limit = \"most\"",
            "`gpu_mem_limit` must be a size such as \"10 GB\" or \"512 MB\", a share such as \"80%\", or \"auto\"",
        ),
        (
            "order = [\"level\", \"size\"]",
            "`order` has \"size\", but there are only \"level\", \"turns\"",
        ),
    ] {
        assert_eq!(bad(text).to_string(), format!("line 1: {message}"));
    }
    let nowhere = Fault {
        line: None,
        message: "no".into(),
    };
    assert_eq!(nowhere.to_string(), "no");
}

#[test]
fn every_kind_of_fault_names_its_line() {
    for (text, line, part) in [
        // Not TOML.
        ("settle = \"5s\"\nreserve\n", 2, "expected `=`"),
        ("settle = \"5s\"\nreserve = \n", 2, "quoted"),
        ("settle = \"5s\"\nreserve = 10 GB\n\n", 2, "`10 GB`"),
        ("\r\nreserve = \"10 GB\r\n", 2, "string"),
        ("settle = \"5s\"\norder = [\"level\"", 2, "unclosed"),
        ("settle = \"5s\"\norder = [\"level\"\n", 2, "unclosed"),
        ("[folder_level]\n/Users/me = \"raise\"", 2, "key"),
        // Twice the same.
        (
            "settle = \"5s\"\n\nsettle = \"5s\"",
            3,
            "duplicate key: `settle`",
        ),
        ("[folder_level]\n\n[folder_level]", 3, "duplicate key"),
        (
            "[folder_level]\n\"/a\" = \"raise\"\n\"/a\" = \"raise\"",
            3,
            "duplicate key",
        ),
        (
            "order = [\n\"level\",\n\"turns\",\n\"level\"]",
            4,
            "\"level\" twice",
        ),
        // Not a key.
        ("\nreserved = 10", 2, "`reserved` is not a key"),
        ("\nReserve = 10", 2, "`Reserve` is not a key"),
        ("\n\"\" = 10", 2, "`` is not a key"),
        ("\n[memory]\nreserve = 10", 2, "`memory` is not a key"),
        ("\n[[order]]", 2, "`order` must be a list"),
        ("\nreserve.least = 10", 2, "`reserve` must be"),
        // The first wrong line counts, not the first key by name.
        ("settle = 1\nreserve = \"no\"\nanything = 1", 1, "`settle`"),
        // `order`.
        ("\norder = \"level\"", 2, "must be a list"),
        ("order = [\n\"level\",\n\n2]", 4, "must be a list"),
        ("order = [\"level\",\n\"size\"]", 2, "\"size\""),
        ("order = [\n\"Level\"]", 2, "\"Level\""),
        // `folder_level`.
        ("\nfolder_level = \"raise\"", 2, "must be a table"),
        ("\n[[folder_level]]", 2, "must be a table"),
        ("[folder_level]\n\n\"website\" = \"raise\"", 3, "whole path"),
        ("[folder_level]\n\"~/website\" = \"raise\"", 2, "whole path"),
        (
            "[folder_level]\nreserve = 10",
            2,
            "belong above [folder_level]",
        ),
        ("[folder_level]\n\"/a/../b\" = \"raise\"", 2, "without `..`"),
        (
            "[folder_level]\n\"/a\" = \"up\"",
            2,
            "\"raise\" or \"lower\"",
        ),
        ("[folder_level]\n\"/a\" = 1", 2, "\"raise\" or \"lower\""),
        (
            "[folder_level]\n\"/no/a\" = \"raise\"\n\"/no//a/\" = \"lower\"",
            3,
            "same folder",
        ),
        // `shares`.
        ("\nshares = 5", 2, "must be a table"),
        ("[shares]\n\nLicense = 1", 3, "begin with a small letter"),
        ("[shares]\nmem = 1", 2, "`mem` below [shares] cannot be"),
        ("[shares]\ngpu = 0", 2, "must be from 1 to 1000000"),
        ("[shares]\nsite = 1_000_001", 2, "must be from 1 to 1000000"),
        ("[shares]\nsite = \"2\"", 2, "whole number"),
        ("[shares]\nreserve = \"15%\"", 2, "belong above [shares]"),
        ("[folder_level]\ngpu = 5", 2, "belong above [folder_level]"),
        (
            "[shares]\na=1\nb=1\nc=1\nd=1\ngpu=60\ne=1\nf=1\ng=1\nh=1\ni=1",
            11,
            "at most 8 shares",
        ),
        ("\ngpu_share_default = 101", 2, "`gpu` below [shares] (100)"),
        ("gpu_slots = 1\n[shares]\ngpu = 40", 3, "(50) must not be"),
        (
            "gpu_share_default = 41\n[shares]\ngpu = 40",
            3,
            "`gpu_share_default` (41)",
        ),
        // Together.
        (
            "\nreserve = \"10%\"",
            2,
            "less than `danger_line` (9830 MB)",
        ),
        ("\ndanger_line = \"20%\"", 2, "`reserve` (9830 MB)"),
        ("reserve = 10\n\ndanger_line = 11", 3, "`reserve` (10 GB)"),
        (
            "danger_line = 11\n\n\nreserve = 10",
            4,
            "`danger_line` (11 GB)",
        ),
    ] {
        let fault = bad(text);
        assert_eq!(fault.line, Some(line), "{text}\n{fault}");
        assert!(fault.message.contains(part), "{text}\n{fault}");
    }
}

#[test]
fn what_is_odd_but_allowed_gets_a_hint() {
    for (text, hint) in [
        (
            "\nreserve = \"15%\"",
            "line 2: `reserve` and `danger_line` are the same",
        ),
        (
            "danger_line = \"15%\"",
            "line 1: `reserve` and `danger_line` are the same",
        ),
        (
            "danger_line = 8\nreserve = 8",
            "line 2: `reserve` and `danger_line` are the same",
        ),
        (
            "\norder = [\"turns\"]",
            "line 2: with this `order` the level of a job has no effect",
        ),
        (
            "order = []",
            "line 1: with this `order` the level of a job has no effect",
        ),
        (
            "order = [\"turns\", \"level\"]",
            "line 1: with this `order` the level of a job has no effect",
        ),
        (
            "[folder_level]\n\"/no/such/folder\" = \"raise\"",
            "line 2: the folder `/no/such/folder` cannot be found",
        ),
        (
            "page_rate_yellow = 60_000",
            "line 1: `page_rate_yellow` should not be more than `page_rate_red`",
        ),
        (
            "stop_grace_critical = \"11s\"\nstuck_after_critical = \"12s\"",
            "line 1: `stop_grace_critical` should not be more than `stop_grace`",
        ),
        (
            "stop_grace = \"90s\"",
            "line 1: `stop_grace` should not be more than `stuck_after`",
        ),
        (
            "stuck_after_critical = \"2s\"",
            "line 1: `stop_grace_critical` should not be more than `stuck_after_critical`",
        ),
        (
            "stuck_after_critical = \"2m\"",
            "line 1: `stuck_after_critical` should not be more than `stuck_after`",
        ),
        (
            "calm_before_rerun_second = \"5s\"",
            "line 1: `calm_before_rerun` should not be more",
        ),
        (
            "danger_line = 5\nreserve = \"9%\"",
            "line 2: `reserve` is less than 10%",
        ),
        (
            "gpu_slots = 5",
            "line 1: `gpu_slots` is 5. With more than 4 jobs",
        ),
        (
            "gpu_mem_limit = 47",
            "line 1: `gpu_mem_limit` is more than 90%",
        ),
        (
            "gpu_mem_limit = \"91%\"",
            "line 1: `gpu_mem_limit` is more than 90%",
        ),
        (
            "log_max = 30\nlog_total = 25",
            "line 2: `log_max` should not be more than `log_total`",
        ),
        (
            "log_keep = \"3d\"\nkeep_days = 2",
            "line 2: `log_keep` should not be more than `keep_days`",
        ),
    ] {
        let hints = good(text).hints;
        assert_eq!(hints.len(), 1, "{text}\n{hints:?}");
        assert!(hints[0].starts_with(hint), "{text}\n{hints:?}");
    }
    for text in [
        "reserve = 12\ndanger_line = 10",
        "order = [\"level\"]",
        "order = [\"level\", \"turns\"]",
        "[folder_level]\n\"/\" = \"lower\"",
        "gpu_mem_limit = 46",
        "gpu_mem_limit = \"90%\"",
        "gpu_slots = 4",
        "danger_line = 5\nreserve = \"10%\"",
        "[shares]\ngpu = 1_000_000\nlicense = 1",
        "gpu_share_default = 40\n[shares]\ngpu = 40",
    ] {
        assert_eq!(good(text).hints, [""; 0], "{text}");
    }
}

#[test]
fn the_order_is_taken_as_it_is_written() {
    for (text, wanted) in [
        ("order = [\"level\", \"turns\"]", &["level", "turns"][..]),
        ("order = [\"turns\", \"level\"]", &["turns", "level"]),
        ("order = [\"level\"]", &["level"]),
        ("order = [\"turns\"]", &["turns"]),
        ("order = []", &[]),
    ] {
        assert_eq!(order(&good(text).rules), wanted);
    }
}

#[test]
fn folders_are_resolved_to_where_they_really_are() {
    let dir = TempDir::new("config");
    let real = dir.path().canonicalize().unwrap();
    std::fs::create_dir(dir.path().join("site")).unwrap();
    std::os::unix::fs::symlink("site", dir.path().join("link")).unwrap();
    let (written, real) = (dir.path().display(), real.display());

    let text = format!(
        "[folder_level]\n\"{written}/link/\" = \"raise\"\n\"{written}/later/on\" = \"lower\""
    );
    let loaded = good(&text);
    let wanted = [
        (format!("{real}/site"), Shift::Raise),
        // Not there yet, but the folders above it are.
        (format!("{real}/later/on"), Shift::Lower),
    ];
    assert_eq!(loaded.rules.folder_level, wanted);
    assert_eq!(loaded.hints.len(), 1);
    assert!(
        loaded.hints[0].starts_with("line 3: "),
        "{:?}",
        loaded.hints
    );

    let text =
        format!("[folder_level]\n\"{written}/link\" = \"raise\"\n\"{written}/site\" = \"raise\"");
    let fault = bad(&text);
    assert_eq!(fault.line, Some(3), "{fault}");
    assert!(fault.message.contains("same folder"), "{fault}");
}

#[test]
fn shares_are_taken_as_they_are_written() {
    let shares = |text: &str| good(text).rules.shares.into_iter().collect::<Vec<_>>();
    let gpu = ("gpu".to_owned(), 100);
    assert_eq!(shares(""), std::slice::from_ref(&gpu));
    let license = ("license".to_owned(), 2);
    assert_eq!(shares("[shares]\nlicense = 2"), [gpu, license], "it stays");
    assert_eq!(shares("shares.gpu = 250"), [("gpu".to_owned(), 250)]);
    let eight = "[shares]\na=1\nb=1\nc=1\nd=1\ne=1\nf=1\ng=1\nh=1\ngpu=60";
    assert_eq!(shares(eight).len(), 9);
}

#[test]
fn a_gpu_limit_may_be_a_share_of_what_macos_allows() {
    let rules = |text: &str| good(text).rules;
    let auto = rules("gpu_mem_limit = \"auto\"");
    assert_eq!((auto.gpu_mem_limit_mb, auto.gpu_mem_percent), (None, 80));
    let share = rules("gpu_mem_limit = \"70%\"");
    assert_eq!((share.gpu_mem_limit_mb, share.gpu_mem_percent), (None, 70));
}

#[test]
fn a_gpu_limit_that_cannot_be_checked_is_taken_with_a_hint() {
    let unknown = Machine {
        gpu_limit_mb: None,
        ..MACHINE
    };
    let loaded = parse("gpu_mem_limit = 60", &unknown).unwrap();
    assert_eq!(loaded.rules.gpu_mem_limit_mb, Some(61_440));
    assert_eq!(loaded.hints.len(), 1);
    // More than there is cannot be right in any case.
    assert!(parse("gpu_mem_limit = 65", &unknown).is_err());
    let auto = parse("gpu_mem_limit = \"auto\"", &unknown).unwrap();
    assert_eq!((auto.rules.gpu_mem_limit_mb, auto.hints.len()), (None, 0));
}

#[test]
fn even_with_the_slowest_checks_a_shortage_is_noticed() {
    let rules = good("check_every = \"2s\"").rules;
    let mut gauge = Gauge::default();
    for n in 0..7 {
        // Each of them two seconds late.
        gauge.read(
            Some(Reading {
                at_ms: 1_000 + n * (rules.check_every_ms + 2_000),
                available_mb: 1_000,
                pressure: 2,
                pages_back: 0,
                swap_mb: 0,
            }),
            &rules,
        );
    }
    assert_eq!(gauge.danger(), Some(Danger::Red));
}

fn at_start(text: &str) -> Applied {
    applied(Ok(text.to_owned()), &MACHINE)
}

#[test]
fn settings_in_use_that_are_lost_or_wrong_are_replaced_by_the_first_values() {
    let gone = io::Error::from(io::ErrorKind::NotFound);
    let locked = io::Error::from(io::ErrorKind::PermissionDenied);
    for (text, part) in [
        (Err(gone), "missing"),
        (Err(locked), "cannot be read"),
        (Ok("settle = 5".to_owned()), "line 1: `settle`"),
        (Ok("newer_key = 5".to_owned()), "line 1: `newer_key`"),
        (Ok("settle = \"5s\"\norder = [".to_owned()), "line 2"),
        // An unknown rule is forgiven only if nothing else is wrong.
        (Ok("order = [\"size\"]\nsettle = 5".to_owned()), "line 2"),
        (Ok("order = [\"size\", \"size\"]".to_owned()), "twice"),
        (
            Ok("reserve = 5\norder = [\"size\"]".to_owned()),
            "`reserve`",
        ),
    ] {
        let shown = format!("{text:?}");
        let Applied::Broken(rules, why) = applied(text, &MACHINE) else {
            panic!("{shown}");
        };
        assert_eq!(what_counts(&rules), what_counts(&defaults(&MACHINE)));
        assert!(why.contains(part), "{shown}: {why}");
    }
}

#[test]
fn an_unknown_rule_in_the_settings_in_use_leaves_the_rest_in_force() {
    let text = "settle = \"5s\"\norder = [\"turns\", \"size\"]\nkeep_days = 7";
    let Applied::OrderUnknown(loaded, why) = at_start(text) else {
        panic!("that alone does no harm");
    };
    assert_eq!(order(&loaded.rules), ["level", "turns"]);
    assert_eq!((loaded.rules.settle_ms, loaded.rules.keep_days), (5_000, 7));
    assert!(
        why.starts_with("line 2: ") && why.contains("\"size\""),
        "{why}"
    );
    assert_eq!(bad(text).line, Some(2), "but it cannot be put into use");
}

#[test]
fn settings_in_use_that_are_fine_stay_as_they_are() {
    let text = "settle = \"5s\"\norder = [\"turns\"]";
    let Applied::Fine(loaded) = at_start(text) else {
        panic!("nothing is wrong with it");
    };
    assert_eq!(what_counts(&loaded.rules), what_counts(&good(text).rules));
    assert_eq!(loaded.hints, good(text).hints);
}

#[test]
fn if_macos_allows_the_gpu_less_than_before_the_smaller_number_counts() {
    let Applied::Fine(loaded) = at_start("\ngpu_mem_limit = 60") else {
        panic!("an update of macOS must not stop the queue");
    };
    assert_eq!(loaded.rules.gpu_mem_limit_mb, MACHINE.gpu_limit_mb);
    assert_eq!(loaded.hints.len(), 1);
    assert!(loaded.hints[0].starts_with("line 2: `gpu_mem_limit`"));
}

#[test]
fn any_difference_is_a_change() {
    let changed = |file: &str, in_use: &str| changed(file, in_use, &MACHINE);
    assert!(!changed(TEMPLATE, TEMPLATE));
    assert!(changed("settle = \"5s\"", "settle = \"6s\""));
    assert!(changed("# a comment", ""));
    // The copy always ends with a line end.
    assert!(!changed("settle = \"5s\"", "settle = \"5s\"\n"));
    // A first value that somebody has written down anyway.
    let file = "log_keep = \"24h\"\nstop_grace = \"5s\"\n";
    for in_use in [file, "#log_keep = \"24h\"\nstop_grace = \"5s\"\n"] {
        assert!(!changed(file, in_use), "{in_use}");
    }
    assert!(changed(file, "stop_grace = \"5s\"\n"));
    // Nobody can read this, so there is nothing to compare but the text.
    assert!(changed("nonsense", ""));
}

#[test]
fn the_copy_has_only_what_somebody_has_changed() {
    let short = |text: &str| changes(text, &MACHINE);
    for untouched in [
        "",
        TEMPLATE,
        "settle = \"5s\" # soon\n\n[folder_level]\n\"/a\" = \"raise\"",
        "[shares]\ngpu = 100\nlicense = 2\n",
        // An earlier version knows these. If their first values change one day,
        // whoever has written them down still gets what they say.
        "settle = \"10s\"\nkeep_days = 30\nlog_max = \"50 MB\"\ngpu_mem_limit = \"auto\"\n",
        "order = [\n  \"level\",\n  \"turns\",\n]\n",
        // An older version may have been put back.
        "order = [\"size\"]\n",
        "nonsense",
    ] {
        assert_eq!(short(untouched), untouched);
    }
    for (text, expected) in [
        ("log_keep = \"24h\"", "#log_keep = \"24h\""),
        // The same in other words.
        ("log_keep = \"1d\"\r\n", "#log_keep = \"1d\"\r\n"),
        (
            "reserve = 20\n  gpu_share_default = 50 # as before\nsettle = \"5s\"\n",
            "reserve = 20\n#  gpu_share_default = 50 # as before\nsettle = \"5s\"\n",
        ),
        (
            "shares = {\n  gpu = 100\n}\nsettle = \"5s\"\n",
            "#shares = {\n#  gpu = 100\n#}\nsettle = \"5s\"\n",
        ),
        ("gpu_mem_limit = \"80%\"", "#gpu_mem_limit = \"80%\""),
        (
            "settle = \"5s\"\n[shares]\n# a\n\ngpu = 100",
            "settle = \"5s\"\n#[shares]\n# a\n\n#gpu = 100",
        ),
        ("shares = { gpu = 100 }\n", "#shares = { gpu = 100 }\n"),
        ("shares.gpu = 100\n", "#shares.gpu = 100\n"),
    ] {
        assert_eq!(short(text), expected);
        assert_eq!(
            what_counts(&good(expected).rules),
            what_counts(&good(text).rules)
        );
    }
    // Every first value, spelled out.
    let keys: String = everything_set()
        .lines()
        .filter(|line| !line.starts_with("license"))
        .map(|line| format!("{line}\n"))
        .collect();
    let short = short(&keys);
    let (out, left): (Vec<_>, Vec<_>) = short.lines().partition(|line| line.starts_with('#'));
    assert_eq!(
        out,
        [
            "#gpu_share_default = 50",
            "#log_keep = \"24h\"",
            "#[shares]",
            "#gpu = 100"
        ]
    );
    assert_eq!(left.len(), 36, "a new key belongs into `NEW`: {left:?}");
}

/// Always the same numbers, so that a failure can be repeated.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

const SCRAPS: &[&str] = &[
    "\"",
    "'",
    "\"\"\"",
    "=",
    "[",
    "]",
    "[[",
    "{",
    "}",
    ",",
    ".",
    "#",
    "\n",
    "\r",
    "\r\n",
    "\0",
    "\\",
    "\\u0000",
    "\\uD800",
    " ",
    "-",
    "_",
    "%",
    "0",
    "9",
    "99999999999999999999999999999999999",
    "1e999",
    "nan",
    "inf",
    "0x",
    "0xffffffffffffffffffff",
    "true",
    "\"auto\"",
    "\"100%\"",
    "GB",
    "ms",
    "1979-05-27T07:32:00Z",
    "\u{e9}",
    "\u{6f22}",
    "\u{feff}",
    "\u{202e}",
    "order = [\"turns\"]\n",
    "[folder_level]\n",
    "\"/no/such\" = \"raise\"\n",
    "\"/tmp/\" = \"lower\"\n",
    "/..",
    "reserve = 1\n",
];

fn damage(text: &mut Vec<char>, dice: &mut Dice) {
    let at = dice.below(text.len() + 1);
    let to = (at + dice.below(12)).min(text.len());
    match dice.below(5) {
        0 => drop(text.drain(at..to)),
        1 => text.truncate(at),
        2 => {
            let copy = text[at..to].to_vec();
            let there = dice.below(text.len() + 1);
            text.splice(there..there, copy);
        }
        3 => {
            let scrap = SCRAPS[dice.below(SCRAPS.len())];
            text.splice(at..to, scrap.chars());
        }
        _ => {
            let scrap = SCRAPS[dice.below(SCRAPS.len())];
            text.splice(at..at, scrap.chars());
        }
    }
}

#[test]
fn no_damaged_file_makes_it_crash_or_gets_nonsense_through() {
    let whole: Vec<char> = everything_set().chars().collect();
    let mut dice = Dice(0x5eed);
    let (mut accepted, mut refused) = (0, 0);
    for _ in 0..6_000 {
        let mut text = whole.clone();
        for _ in 0..=dice.below(4) {
            damage(&mut text, &mut dice);
        }
        let text: String = text.into_iter().collect();
        let at_start = at_start(&text);
        match parse(&text, &MACHINE) {
            Ok(Loaded { rules: r, .. }) => {
                accepted += 1;
                assert!(matches!(at_start, Applied::Fine(_)), "{text}");
                assert!(
                    r.danger_line_mb >= 512 && r.danger_line_mb <= r.reserve_mb,
                    "{text}"
                );
                assert!(r.reserve_mb < r.total_mb, "{text}");
                assert!((500..=2_000).contains(&r.check_every_ms), "{text}");
                assert!(r.max_unfinished > 0 && r.gpu_slots != Some(0), "{text}");
            }
            Err(fault) => {
                refused += 1;
                let line = fault
                    .line
                    .unwrap_or_else(|| panic!("no line: {fault}\n{text}"));
                assert!(
                    (1..=text.lines().count().max(1)).contains(&line),
                    "{fault}\n{text}"
                );
                assert!(!fault.message.contains('\n'), "{fault}\n{text}");
            }
        }
    }
    assert!(
        accepted > 100 && refused > 1_000,
        "{accepted} and {refused}"
    );
}

#[test]
fn endless_nesting_is_refused_and_does_not_use_up_the_stack() {
    for piece in ["[", "{a=", "a."] {
        let text = format!("\nreserve = {}", piece.repeat(100_000));
        assert_eq!(bad(&text).line, Some(2), "{piece}");
    }
    assert_eq!(bad(&"a.".repeat(100_000)).line, Some(1));
}
