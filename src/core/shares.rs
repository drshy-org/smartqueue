//! Shares: how much of something a job takes for as long as it is there. The
//! settings say how much there is of each kind. Nothing is measured: a share
//! is a word given by whoever submits the job.
//!
//! One kind is always there, `gpu`. What it counts is up to people; the total
//! of 100 suggests per cent.

use std::collections::{BTreeMap, BTreeSet};

/// By kind. What one job takes, or how much there is.
pub type Shares = BTreeMap<String, u32>;

pub const GPU: &str = "gpu";
pub const GPU_TOTAL: u32 = 100;
/// What a job takes that uses the GPU and does not say how much of it.
pub const GPU_DEFAULT: u32 = 50;
pub const MOST: u32 = 1_000_000;
/// Besides `gpu`.
pub const MOST_KINDS: usize = 8;
const LONGEST_NAME: usize = 32;

/// Memory has its own limits, which are measured.
const TAKEN: [&str; 3] = ["mem", "memory", "gpu_mem"];

/// Whether a kind may have this name. If not, what is wrong with it.
pub fn check_name(name: &str) -> Result<(), String> {
    let inner = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-';
    let is_name = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(inner)
        && name.len() <= LONGEST_NAME;
    if !is_name {
        return Err(format!(
            "must begin with a small letter, followed by at most {} small letters, digits, `_` or `-`",
            LONGEST_NAME - 1
        ));
    }
    if TAKEN.contains(&name) {
        return Err("cannot be the name of a share, because memory has settings of its own".into());
    }
    Ok(())
}

/// What a job takes that has been submitted with `given`.
pub fn complete(given: &Shares, uses_gpu: bool, gpu_default: u32) -> Shares {
    let mut shares = given.clone();
    if uses_gpu {
        shares.entry(GPU.to_owned()).or_insert(gpu_default);
    }
    shares
}

/// The first kind that can never be had, and why.
pub fn never_fits(shares: &Shares, totals: &Shares) -> Option<String> {
    shares.iter().find_map(|(name, &wants)| {
        let Some(&total) = totals.get(name) else {
            let known: Vec<_> = totals.keys().map(String::as_str).collect();
            return Some(format!(
                "there is no share `{name}` in the settings, only {}",
                known.join(", ")
            ));
        };
        (wants > total).then(|| format!("it takes {wants} of `{name}`, and there are only {total}"))
    })
}

/// Who has something of its own that is still there. The same thing may be on
/// several lists, because nobody knows whose it is, but it belongs to only one
/// of them. If there are not enough for all, those that come first have one.
/// Whoever has an empty list does not know yet, and counts.
pub fn have_their_own(lists: &[BTreeSet<u64>]) -> Vec<bool> {
    fn find(
        who: usize,
        lists: &[BTreeSet<u64>],
        owners: &mut BTreeMap<u64, usize>,
        tried: &mut BTreeSet<u64>,
    ) -> bool {
        lists[who].iter().any(|&thing| {
            // Whoever has it already may do with another one.
            let is_free = tried.insert(thing)
                && match owners.get(&thing) {
                    Some(&other) => find(other, lists, owners, tried),
                    None => true,
                };
            if is_free {
                owners.insert(thing, who);
            }
            is_free
        })
    }
    let mut owners = BTreeMap::new();
    (0..lists.len())
        .map(|who| lists[who].is_empty() || find(who, lists, &mut owners, &mut BTreeSet::new()))
        .collect()
}

/// For people, such as `gpu 50, license 1`.
pub fn show(shares: &Shares) -> String {
    let parts: Vec<_> = shares
        .iter()
        .map(|(n, much)| format!("{n} {much}"))
        .collect();
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn shares(of: &[(&str, u32)]) -> Shares {
        of.iter().map(|&(name, n)| (name.to_owned(), n)).collect()
    }

    #[test]
    fn names() {
        for good in ["gpu", "a", "license-2", "test_farm", &"a".repeat(32)] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "2a",
            "_a",
            "-a",
            "Gpu",
            "a b",
            "é",
            "a.b",
            "mem",
            "memory",
            "gpu_mem",
            &"a".repeat(33),
        ] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_who_uses_the_gpu_and_says_nothing_gets_the_usual_share() {
        let license = shares(&[("license", 1)]);
        assert_eq!(complete(&license, false, 50), license);
        let both = shares(&[("gpu", 50), ("license", 1)]);
        assert_eq!(complete(&license, true, 50), both);
        let own = shares(&[("gpu", 7)]);
        assert_eq!(complete(&own, true, 50), own);
        assert_eq!(complete(&own, false, 50), own);
    }

    #[test]
    fn what_can_never_be_had() {
        let totals = shares(&[("gpu", 100), ("license", 2)]);
        assert_eq!(never_fits(&shares(&[]), &totals), None);
        assert_eq!(never_fits(&totals, &totals), None);
        let much = never_fits(&shares(&[("gpu", 101)]), &totals).unwrap();
        assert!(much.contains("101") && much.contains("only 100"), "{much}");
        let other = never_fits(&shares(&[("gpu", 1), ("other", 1)]), &totals).unwrap();
        assert!(
            other.contains("`other`") && other.contains("gpu, license"),
            "{other}"
        );
    }

    #[test]
    fn everybody_counts_who_can_have_something_of_its_own() {
        let have = |lists: &[&[u64]]| {
            let lists: Vec<_> = lists.iter().map(|l| l.iter().copied().collect()).collect();
            have_their_own(&lists)
        };
        assert_eq!(have(&[]), [false; 0]);
        // There is one for two, or for three.
        assert_eq!(have(&[&[7], &[7]]), [true, false]);
        assert_eq!(have(&[&[7], &[7], &[7]]), [true, false, false]);
        // The first one has another one as well, whichever comes first.
        assert_eq!(have(&[&[1, 7], &[7]]), [true, true]);
        assert_eq!(have(&[&[7, 9], &[7]]), [true, true]);
        assert_eq!(have(&[&[1, 2], &[1, 2], &[1, 2]]), [true, true, false]);
        // The first two have to change places for the third.
        assert_eq!(have(&[&[1, 2], &[2, 3], &[1]]), [true, true, true]);
        // Nobody has looked yet.
        assert_eq!(have(&[&[7], &[], &[7]]), [true, true, false]);
    }
}
