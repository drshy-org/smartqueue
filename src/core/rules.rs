//! Every number that the rules use, already converted for this machine. The
//! text in the configuration file is read elsewhere.

use super::model::{Job, Level};
use super::order::Rule;
use super::shares::{self, Shares};

/// How much of what macOS lets the GPU use is for GPU jobs.
pub const GPU_MEM_PERCENT: u64 = 80;

/// Move the jobs of a folder one level up or down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Raise,
    Lower,
}

#[derive(Clone, Debug)]
pub struct Rules {
    pub total_mb: u64,
    pub reserve_mb: u64,
    pub danger_line_mb: u64,
    /// Pages a second.
    pub page_rate_yellow: u64,
    pub page_rate_red: u64,
    pub swap_growth_mb: u64,
    pub check_every_ms: u64,

    pub start_timeout_ms: u64,
    /// If the scheduler itself cannot start anything without crashing, it
    /// tries again after so long.
    pub start_pause_secs: i64,
    pub max_start_failures: u32,
    pub stop_grace_secs: u32,
    pub stop_grace_critical_secs: u32,
    pub settle_ms: u64,
    pub stuck_after_ms: u64,
    pub stuck_after_critical_ms: u64,
    /// What the main command leaves behind gets this long to end by itself.
    pub leftover_wait_ms: u64,
    pub calm_ms: u64,
    /// For a job that has been stopped twice already.
    pub calm_second_ms: u64,
    /// If a job is asked to stop and nobody here has asked, macOS may be
    /// shutting down. Starting another one would only have it cut off.
    pub after_signal_ms: u64,
    pub max_memory_stops: u32,
    pub max_interruptions: u32,
    pub over_request_percent: u64,
    pub ledger_wait_ms: u64,

    /// Which rule comes first. First come, first served is always the last.
    pub order: Vec<(&'static str, Rule)>,
    /// Real paths. The innermost folder counts.
    pub folder_level: Vec<(String, Shift)>,
    pub big_job_wait_ms: u64,
    pub big_job_passes: u32,

    /// How much there is of each kind. `gpu` is always one of them.
    pub shares: Shares,
    /// What a job takes that uses the GPU and does not say how much of it.
    pub gpu_share_default: u32,

    /// `None`: as many as the machine has survived so far.
    pub gpu_slots: Option<u32>,
    /// `None`: `gpu_mem_percent` of what macOS lets the GPU use.
    pub gpu_mem_limit_mb: Option<u64>,
    pub gpu_mem_percent: u64,
    pub gpu_auto_stop: bool,
    pub gpu_leak_mb: u64,
    pub gpu_leak_after_ms: u64,
    /// So many unexpected restarts within a day, and GPU jobs stay out.
    pub gpu_crash_hold: u32,

    pub long_run_ms: u64,
    pub disk_min_mb: u64,
    pub log_max_mb: u64,
    pub log_total_mb: u64,
    /// Logs are deleted so long after the end of their job.
    pub log_keep_ms: u64,
    pub keep_days: u32,
    pub max_unfinished: u32,
}

impl Rules {
    pub fn for_machine(total_mb: u64, disk_mb: u64) -> Self {
        Rules {
            total_mb,
            reserve_mb: percent(total_mb, 15.0),
            danger_line_mb: percent(total_mb, 15.0),
            page_rate_yellow: 10_000,
            page_rate_red: 50_000,
            swap_growth_mb: 1024,
            check_every_ms: 1_000,
            start_timeout_ms: 30_000,
            start_pause_secs: 600,
            max_start_failures: 3,
            stop_grace_secs: 10,
            stop_grace_critical_secs: 3,
            settle_ms: 10_000,
            stuck_after_ms: 60_000,
            stuck_after_critical_ms: 10_000,
            leftover_wait_ms: 10_000,
            calm_ms: 30_000,
            calm_second_ms: 300_000,
            after_signal_ms: 30_000,
            max_memory_stops: 3,
            max_interruptions: 3,
            over_request_percent: 25,
            ledger_wait_ms: 2_000,
            order: super::order::RULES.to_vec(),
            folder_level: Vec::new(),
            big_job_wait_ms: 900_000,
            big_job_passes: 5,
            shares: Shares::from([(shares::GPU.to_owned(), shares::GPU_TOTAL)]),
            gpu_share_default: shares::GPU_DEFAULT,
            gpu_slots: None,
            gpu_mem_limit_mb: None,
            gpu_mem_percent: GPU_MEM_PERCENT,
            gpu_auto_stop: false,
            gpu_leak_mb: 4096,
            gpu_leak_after_ms: 600_000,
            gpu_crash_hold: 2,
            long_run_ms: 12 * 3_600_000,
            disk_min_mb: 40_960.min(disk_mb / 10),
            log_max_mb: 50,
            log_total_mb: 5_120,
            log_keep_ms: 24 * 3_600_000,
            keep_days: 30,
            max_unfinished: 1_000,
        }
    }

    /// The most that any job can get, even if it is alone.
    pub fn most_mb(&self) -> u64 {
        self.total_mb.saturating_sub(self.reserve_mb)
    }

    /// Whether we may stop this job to save the others. Stopping whoever uses
    /// the GPU can bring down the whole machine, so that has to be allowed.
    pub fn may_stop(&self, job: &Job) -> bool {
        job.can_stop && (!job.uses_gpu || self.gpu_auto_stop)
    }

    pub fn swap_growth_yellow_mb(&self) -> u64 {
        self.swap_growth_mb / 4
    }

    /// The level that counts: the submitted one, moved by the folder, unless
    /// somebody has set it by hand.
    pub fn level(&self, submitted: Level, set: Option<Level>, folder: &str) -> Level {
        if let Some(set) = set {
            return set;
        }
        let innermost = self
            .folder_level
            .iter()
            .filter(|(path, _)| is_inside(folder, path))
            .max_by_key(|(path, _)| path.len());
        match innermost {
            Some((_, Shift::Raise)) => submitted.raised(),
            Some((_, Shift::Lower)) => submitted.lowered(),
            None => submitted,
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn percent(of: u64, share: f64) -> u64 {
    (of as f64 * share / 100.0) as u64
}

/// Whole parts of the path count: `/a/b` is not inside `/a/bc`.
fn is_inside(folder: &str, outer: &str) -> bool {
    match folder.strip_prefix(outer.trim_end_matches('/')) {
        Some(rest) => rest.is_empty() || rest.starts_with('/'),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_numbers() {
        let r = Rules::for_machine(65_536, 2_000_000);
        assert_eq!((r.reserve_mb, r.danger_line_mb), (9_830, 9_830));
        assert_eq!(r.most_mb(), 55_706);
        assert_eq!(r.disk_min_mb, 40_960);
        assert_eq!(Rules::for_machine(8_192, 250_000).disk_min_mb, 25_000);
    }

    #[test]
    fn folders_move_the_level() {
        let mut r = Rules::for_machine(65_536, 1_000_000);
        r.folder_level = vec![
            ("/work".into(), Shift::Lower),
            ("/work/site".into(), Shift::Raise),
        ];
        for (folder, level) in [
            ("/work/site", Level::High),
            ("/work/site/deep/inside", Level::High),
            ("/work/site-old", Level::Low),
            ("/work", Level::Low),
            ("/workshop", Level::Normal),
            ("/", Level::Normal),
        ] {
            assert_eq!(r.level(Level::Normal, None, folder), level, "{folder}");
        }
        assert_eq!(r.level(Level::Urgent, None, "/work/site"), Level::Urgent);
        assert_eq!(r.level(Level::Low, None, "/work"), Level::Low);
        let by_hand = Some(Level::Low);
        assert_eq!(r.level(Level::High, by_hand, "/work/site"), Level::Low);
        r.folder_level = vec![("/".into(), Shift::Raise)];
        assert_eq!(r.level(Level::Normal, None, "/anywhere"), Level::High);
    }
}
