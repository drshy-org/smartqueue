//! The command line. It passes requests on and never decides anything itself.

use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::client::{self, answer};
use crate::config::{remind_secs, size_mb, whole_mb};
use crate::core::load::{Busy, RunLoad};
use crate::core::model::{JobId, Level, State};
use crate::core::reconcile::NO_FOLDER;
use crate::core::shares::{self, Shares};
use crate::core::units::time;
use crate::files::exit;
use crate::mac::clock::SystemClock;
use crate::mac::memory::MacMemory;
use crate::mac::{disk, gpu, open, sys};
use crate::name::{HOME_ENV, LABEL_ENV, NAME, RUN, VERSION};
use crate::paths::Home;
use crate::ports::{Alarm, Clock};
use crate::proto::{
    ErrorReply, JobReply, ListReply, LoadReply, MachineReply, Reply, Request, SettingsReply,
    Source, Submit,
};
use crate::sched::Retry;
use crate::{daemon, load, mcp, runner, setup};

/// Whoever reads what we say may stop at any time, as `head` does. That is no
/// reason to end in another way than planned.
macro_rules! out {
    ($($part:tt)*) => {{
        let _ = writeln!(io::stdout(), $($part)*);
    }};
}
macro_rules! complain {
    ($($part:tt)*) => {{
        let _ = writeln!(io::stderr(), $($part)*);
    }};
}

/// Exit codes of `wait`, next to the job's own.
mod code {
    pub const USAGE: i32 = 2;
    pub const ERROR: i32 = 1;
    pub const CANCELLED: i32 = 120;
    pub const GAVE_UP: i32 = 121;
    pub const INTERRUPTED: i32 = 122;
    /// The scheduler could not be asked, or could not say.
    pub const NO_ANSWER: i32 = 123;
    pub const NOT_FINISHED: i32 = 124;
    pub const NOT_STARTED: i32 = 125;
}

fn usage() -> String {
    format!(
        "{NAME} {VERSION}

Usage:
  {NAME} submit --mem SIZE --can-stop yes|no --gpu yes|no [options] -- COMMAND [ARGS...]
      --mem SIZE         the most memory it will use, such as 6 or \"6 GB\" or \"500 MB\"
      --can-stop yes|no  whether it may be stopped half-way and run again from the start
      --gpu yes|no       whether it computes on the GPU
      --share NAME=N     how much it takes of something that is limited, such as
                         gpu=30 out of 100 (repeatable; with --gpu yes the
                         default is gpu=50)
      --kind NAME        a word for jobs that do the same work, so that their
                         runs can be compared; it changes nothing else
      --stop-above SIZE  stop it if it uses more than this, and do not run it again
      --remind-after T   warn if it runs longer than this, such as 30m or 2h
      --level LEVEL      urgent, high, normal or low (default: normal)
      --cwd DIR          where to run it (default: here)
      --request-id ID    submitting the same id twice runs the job once
      --env KEY=VALUE    add to or change the environment (repeatable)
      --by NAME          who is asking (default: the working folder)
  {NAME} status [JOB]    one job, or what is going on
  {NAME} list [--state STATE] [--limit N]
  {NAME} wait JOB [--timeout SECONDS]
  {NAME} cancel JOB [--force]
  {NAME} retry JOB [--mem SIZE] [--stop-above SIZE] [--share NAME=N] [--seen RUN]
                         run a job again that did not succeed, if need be with
                         other shares (NAME=0 drops one)
  {NAME} logs JOB [RUN]  where the output is, and its last lines
  {NAME} machine         memory, disk and GPU as the scheduler sees them
  {NAME} settings        every setting as it counts now, and where it comes from
  {NAME} level JOB LEVEL
  {NAME} reload          use the configuration file as it is now
  {NAME} gpu-resume [--reset]
                         start GPU jobs again after the machine has crashed
  {NAME} setup           let launchd run the scheduler, now and after each login.
                         Also after an update
  {NAME} uninstall [--keep-logs] [--yes]
                         remove all of that, everything that was kept, and
                         the command itself if that is certain to be ours
  {NAME} mcp             answer another program that speaks the Model Context
                         Protocol (that program starts it itself)
  {NAME} daemon          run the scheduler (normally started by launchd)

Add --json to get the plain answer. {HOME_ENV} chooses another folder;
a scheduler there also needs a name of its own in {LABEL_ENV}."
    )
}

enum Failure {
    /// The command line makes no sense.
    Usage(ErrorReply),
    /// An answer from the daemon, or the lack of one.
    Error(ErrorReply),
}

impl From<ErrorReply> for Failure {
    fn from(error: ErrorReply) -> Self {
        Failure::Error(error)
    }
}

fn wrong(message: impl Into<String>) -> Failure {
    Failure::Usage(ErrorReply::bad_value(message))
}

fn missing(message: impl Into<String>) -> Failure {
    Failure::Usage(ErrorReply::missing_field(message))
}

pub fn main() -> i32 {
    let mut args: Vec<String> = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(arg) => args.push(arg),
            Err(_) => {
                complain!("{NAME}: arguments must be valid UTF-8");
                return code::USAGE;
            }
        }
    }
    let json = take_flag(&mut args, "--json");
    let waiting = args.first().is_some_and(|verb| verb == "wait");
    // These two have replaced it or removed it.
    let is_gone = (args.first()).is_some_and(|verb| ["setup", "uninstall"].contains(&&**verb));
    let done = dispatch(args, json);
    // Then it is not known which of them is the older one.
    let is_said = matches!(&done, Err(Failure::Error(error)) if error.code == "not_understood");
    if let Some(version) = (client::OTHER_VERSION.get()).filter(|_| !is_said && !is_gone) {
        complain!(
            "{NAME}: the scheduler has version {version}, and this is {VERSION}; `{NAME} setup` replaces it, and running jobs do not notice"
        );
    }
    match done {
        Ok(code) => code,
        Err(Failure::Usage(error)) => {
            if json {
                print_json(&error);
            } else {
                complain!(
                    "{NAME}: {}. `{NAME} help` shows how it is used.",
                    error.message.trim_end_matches('?')
                );
            }
            // Many programs end with 2 as well, so it would look as if the job
            // had failed.
            if waiting {
                code::NO_ANSWER
            } else {
                code::USAGE
            }
        }
        Err(Failure::Error(error)) => {
            if json {
                print_json(&error);
            } else {
                complain!(
                    "{NAME}: {} ({}). {}.",
                    error.message,
                    error.code,
                    error.advice
                );
            }
            match error.code.as_str() {
                "daemon_down" | "blocked" | "starting" | "not_understood" => code::NO_ANSWER,
                // 1 would look as if the job had failed with that exit code.
                _ if waiting => code::NO_ANSWER,
                _ => code::ERROR,
            }
        }
    }
}

fn dispatch(mut args: Vec<String>, json: bool) -> Result<i32, Failure> {
    if args.is_empty() {
        return Err(missing("say what to do"));
    }
    let verb = args.remove(0);
    // What comes after `--` belongs to the command of the job.
    let mut ours = args.iter().take_while(|arg| *arg != "--");
    let asks_for_help = ours.any(|arg| matches!(arg.as_str(), "--help" | "-h"));
    if asks_for_help || matches!(verb.as_str(), "help" | "--help" | "-h") {
        out!("{}", usage());
        return Ok(0);
    }
    if matches!(verb.as_str(), "version" | "--version") {
        out!("{NAME} {VERSION}");
        return Ok(0);
    }
    // Not in the usage text: the scheduler asks this, without telling it where
    // anything is.
    if verb == "gpu-limit" {
        return Ok(gpu_limit());
    }
    if verb == load::VERB {
        return Ok(load::read(load::is_once(&args)));
    }
    if verb == open::VERB {
        return Ok(open::answer(&args));
    }
    let home = Home::from_env().map_err(wrong)?;
    let request = match verb.as_str() {
        "daemon" => {
            let service = take_flag(&mut args, "--service");
            return Ok(match MacMemory::new() {
                Ok(memory) => daemon::run(&home, own_path(), service, memory),
                Err(error) => {
                    complain!("{NAME}: the memory of the machine cannot be read: {error}");
                    code::ERROR
                }
            });
        }
        RUN => {
            let numbers = args
                .first()
                .and_then(|a| a.parse().ok())
                .zip(args.get(1).and_then(|a| a.parse().ok()));
            let log_max_mb = args.get(2).and_then(|a| a.parse().ok());
            return Ok(numbers.map_or(exit::SETUP, |(job, n)| {
                runner::run(&home, job, n, log_max_mb)
            }));
        }
        "submit" => {
            let (submit, left_out) = read_submit(args)?;
            return show(client::submit(&home, submit, &left_out)?, json);
        }
        "setup" => {
            nothing_else(&args)?;
            return Ok(ended(setup::setup(&home, &own_path())));
        }
        "uninstall" => {
            let keep_logs = take_flag(&mut args, "--keep-logs");
            let sure = take_flag(&mut args, "--yes");
            nothing_else(&args)?;
            return Ok(ended(setup::uninstall(&home, keep_logs, sure)));
        }
        "mcp" => {
            nothing_else(&args)?;
            return Ok(match mcp::serve(home) {
                Ok(()) => 0,
                Err(error) => {
                    complain!("{NAME}: {error}");
                    code::ERROR
                }
            });
        }
        "wait" => return wait(&home, args, json),
        "logs" => return logs(&home, args, json),
        "status" if !args.is_empty() => Request::Status {
            job: one_job(&args)?,
        },
        "status" | "list" => {
            let state = match take_value(&mut args, "--state")? {
                Some(text) => Some(State::parse(&text).ok_or_else(|| {
                    let all: Vec<_> = State::ALL.iter().map(|s| s.as_str()).collect();
                    let all = all.join(", ");
                    wrong(format!("unknown state {text}, there are {all}"))
                })?),
                None => None,
            };
            let limit = match take_value(&mut args, "--limit")? {
                Some(text) => Some(text.parse().map_err(|_| wrong("--limit takes a number"))?),
                None => None,
            };
            nothing_else(&args)?;
            Request::List { state, limit }
        }
        "cancel" => {
            let force = take_flag(&mut args, "--force");
            let request = Request::Cancel {
                job: one_job(&args)?,
                who: here(),
                force,
            };
            let reply = answer(&home, request, None)?;
            if let Reply::Job(job) = &reply
                && job.finished
                && job.state != State::Cancelled
            {
                complain!("nothing was cancelled, because the job had ended already");
            }
            return show(reply, json);
        }
        "retry" => {
            let wish = Retry {
                need_mb: take_size(&mut args, "--mem")?,
                stop_mb: take_size(&mut args, "--stop-above")?,
                shares: take_shares(&mut args, 0)?,
                seen: match take_value(&mut args, "--seen")? {
                    Some(text) => Some(text.parse().map_err(|_| wrong("--seen takes a number"))?),
                    None => None,
                },
            };
            Request::retry(one_job(&args)?, wish)
        }
        "level" => {
            let level = match args.pop() {
                Some(text) if !args.is_empty() => read_level(&text)?,
                _ => return Err(missing("which job, and which level?")),
            };
            Request::Level {
                job: one_job(&args)?,
                level,
                who: here(),
            }
        }
        "reload" => {
            nothing_else(&args)?;
            Request::Reload {}
        }
        "gpu-resume" => {
            let reset = take_flag(&mut args, "--reset");
            nothing_else(&args)?;
            Request::GpuResume { reset, who: here() }
        }
        "machine" => {
            nothing_else(&args)?;
            Request::Machine {}
        }
        "settings" => {
            nothing_else(&args)?;
            return show(client::settings(&home)?, json);
        }
        // Not in the usage text: these exist for tests.
        "test-rerun" => Request::Rerun {
            job: one_job(&args)?,
        },
        "test-stop" => Request::StopForMemory {
            job: one_job(&args)?,
        },
        other => return Err(wrong(format!("unknown command {other}"))),
    };
    show(answer(&home, request, None)?, json)
}

fn ended(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(why) => {
            complain!("{NAME}: {why}");
            code::ERROR
        }
    }
}

fn wait(home: &Home, mut args: Vec<String>, json: bool) -> Result<i32, Failure> {
    client::may_wait()?;
    let limit = match take_value(&mut args, "--timeout")? {
        Some(text) => {
            let seconds: f64 = text.parse().map_err(|_| wrong("--timeout takes seconds"))?;
            let limit = Duration::try_from_secs_f64(seconds);
            Some(limit.map_err(|_| wrong("--timeout takes seconds"))?)
        }
        None => None,
    };
    let reply = client::wait(home, one_job(&args)?, limit, None, || false)?;
    let code = match &reply {
        Reply::Job(job) => wait_code(job),
        _ => code::NO_ANSWER,
    };
    show(reply, json).map(|_| code)
}

fn logs(home: &Home, mut args: Vec<String>, json: bool) -> Result<i32, Failure> {
    let run: Option<u32> = match args.len() {
        2.. => {
            let text = args.remove(1);
            let run = text.parse().ok().filter(|&n| n > 0);
            Some(run.ok_or_else(|| wrong(format!("{text} is not the number of a run")))?)
        }
        _ => None,
    };
    let reply = client::logs(home, one_job(&args)?, run)?;
    match &reply {
        Reply::Job(job) if !json && job.log.is_some() => {
            out!("{}", job.log.as_deref().unwrap_or_default());
            job.last_lines.iter().for_each(|line| out!("{line}"));
            if job.last_lines.is_empty() {
                // This must not look like the output of the job.
                match job.notes.last() {
                    Some(why) => complain!("{why}"),
                    None => complain!("(nothing was written to it)"),
                }
            }
            Ok(0)
        }
        _ => show(reply, json),
    }
}

/// Load Metal, print what it says and end. See `mac::gpu`.
fn gpu_limit() -> i32 {
    sys::end_after(gpu::PATIENCE_SECS);
    match gpu::read_limit_mb() {
        Ok(mb) => {
            out!("{mb}");
            0
        }
        Err(error) => {
            // Not to the error output, which the scheduler does not read.
            out!("{error}");
            code::ERROR
        }
    }
}

/// The path we were started with, so that a stable link stays a stable link.
fn own_path() -> PathBuf {
    let given = std::env::args_os()
        .next()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    given
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| NAME.into())
}

fn working_folder() -> Option<String> {
    let path = std::env::current_dir().ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// Who asks, for the history.
fn here() -> String {
    working_folder().unwrap_or_else(|| NO_FOLDER.into())
}

fn take_flag(args: &mut Vec<String>, name: &str) -> bool {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    match args[..end].iter().position(|a| a == name) {
        Some(at) => {
            args.remove(at);
            true
        }
        None => false,
    }
}

fn take_value(args: &mut Vec<String>, name: &str) -> Result<Option<String>, Failure> {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let Some(at) = args[..end].iter().position(|a| a == name) else {
        return Ok(None);
    };
    if at + 1 >= end {
        return Err(missing(format!("{name} needs a value")));
    }
    args.remove(at);
    Ok(Some(args.remove(at)))
}

fn one_job(args: &[String]) -> Result<JobId, Failure> {
    match args {
        [job] => job
            .parse()
            .map_err(|_| wrong(format!("{job} is not a job number"))),
        [] => Err(missing("say which job, by its number")),
        [_, extra, ..] => Err(wrong(format!("unexpected {extra}"))),
    }
}

fn nothing_else(args: &[String]) -> Result<(), Failure> {
    match args.first() {
        Some(extra) => Err(wrong(format!("unexpected {extra}"))),
        None => Ok(()),
    }
}

/// In MB. A bare number means GB.
fn take_size(args: &mut Vec<String>, name: &str) -> Result<Option<u64>, Failure> {
    let Some(text) = take_value(args, name)? else {
        return Ok(None);
    };
    match size_mb(&text, true).and_then(whole_mb) {
        Some(mb) => Ok(Some(mb)),
        None => Err(wrong(format!(
            "{name} takes a size such as 6, \"6 GB\" or \"500 MB\""
        ))),
    }
}

/// `least`: with 0 a retry takes a share away.
fn take_shares(args: &mut Vec<String>, least: u32) -> Result<Shares, Failure> {
    let mut shares = Shares::new();
    while let Some(text) = take_value(args, "--share")? {
        let share = text.split_once('=');
        let share = share.and_then(|(name, much)| Some((name, much.parse().ok()?)));
        let Some((name, much)) = share.filter(|&(_, much)| much >= least) else {
            let or_none = if least == 0 { ", or 0 to drop it" } else { "" };
            return Err(wrong(format!(
                "--share takes a name and a whole number above 0{or_none}, such as gpu=30, not {text}"
            )));
        };
        if shares.insert(name.to_owned(), much).is_some() {
            return Err(wrong(format!("--share has {name} twice")));
        }
    }
    Ok(shares)
}

fn read_level(text: &str) -> Result<Level, Failure> {
    Level::parse(text).ok_or_else(|| wrong(format!("{text} is not urgent, high, normal or low")))
}

fn yes_or_no(args: &mut Vec<String>, name: &str) -> Result<bool, Failure> {
    // No default on purpose: only whoever submits the job can know.
    match take_value(args, name)?.as_deref() {
        Some("yes") => Ok(true),
        Some("no") => Ok(false),
        None => Err(missing(format!("{name} is needed, yes or no"))),
        _ => Err(wrong(format!("{name} must be yes or no"))),
    }
}

/// Returns the names of the variables that cannot be passed on as well.
fn read_submit(mut args: Vec<String>) -> Result<(Submit, Vec<String>), Failure> {
    let split = args
        .iter()
        .position(|a| a == "--")
        .ok_or_else(|| missing("put -- before the command"))?;
    let command = args.split_off(split + 1);
    let need_mb = take_size(&mut args, "--mem")?
        .ok_or_else(|| missing("--mem is needed: the most memory that the job will use"))?;
    let stop_mb = take_size(&mut args, "--stop-above")?;
    let remind_secs = match take_value(&mut args, "--remind-after")? {
        Some(text) => Some(
            remind_secs(&text)
                .ok_or_else(|| wrong("--remind-after takes a time such as 30m or 2h"))?,
        ),
        None => None,
    };
    let level = match take_value(&mut args, "--level")? {
        Some(text) => read_level(&text)?,
        None => Level::Normal,
    };
    let can_stop = yes_or_no(&mut args, "--can-stop")?;
    let uses_gpu = yes_or_no(&mut args, "--gpu")?;
    let shares = take_shares(&mut args, 1)?;
    let kind = take_value(&mut args, "--kind")?;
    let cwd = match take_value(&mut args, "--cwd")? {
        Some(dir) => std::path::absolute(&dir).map_or(dir, |p| p.to_string_lossy().into_owned()),
        None => working_folder().ok_or_else(|| {
            wrong("the folder that this was started in does not exist any more; choose one with --cwd")
        })?,
    };
    let request_id = take_value(&mut args, "--request-id")?.unwrap_or_else(sys::random_id);
    let submitted_by = take_value(&mut args, "--by")?.unwrap_or_else(|| cwd.clone());
    let (mut env, left_out) = client::environment();
    while let Some(pair) = take_value(&mut args, "--env")? {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| wrong("--env takes KEY=VALUE"))?;
        env.insert(key.into(), value.into());
    }
    if args != ["--"] {
        return Err(wrong(format!("unexpected {}", args[0])));
    }
    let submit = Submit {
        command,
        cwd,
        need_mb,
        stop_mb,
        remind_secs,
        level,
        can_stop,
        uses_gpu,
        shares,
        kind,
        request_id,
        submitted_by,
        env,
        folder_is_gone: false,
    };
    Ok((submit, left_out))
}

fn wait_code(job: &JobReply) -> i32 {
    match job.state {
        State::Succeeded => 0,
        State::Failed => match (job.exit_code, job.signal) {
            (Some(code), _) => code,
            (None, Some(signal)) => 128 + signal,
            (None, None) => code::NOT_STARTED,
        },
        State::Cancelled => code::CANCELLED,
        State::GaveUp => code::GAVE_UP,
        State::Interrupted => code::INTERRUPTED,
        _ => code::NOT_FINISHED,
    }
}

fn print_json(value: &impl serde::Serialize) {
    if let Ok(line) = disk::to_json(value) {
        let _ = io::stdout().write_all(&line);
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn from_gb(gb: f64) -> String {
    crate::core::units::size((gb * 1024.0).round() as u64)
}

fn describe(job: &JobReply) -> String {
    let mut text = format!("job {}: {}", job.job, job.state.as_str());
    if job.attempt > 1 {
        text += &format!(", run {}", job.attempt);
    }
    if job.level != job.submitted_level {
        let (now, before) = (job.level.as_str(), job.submitted_level.as_str());
        text += &format!(", {now} (submitted as {before})");
    } else if job.level != Level::Normal {
        text += &format!(", {}", job.level.as_str());
    }
    if job.reason != job.state.as_str() {
        text += &format!(" ({})", job.reason);
    }
    let mut facts = Vec::new();
    if let Some(ahead) = job.ahead.filter(|&n| n > 0) {
        facts.push(format!("{ahead} before it in line"));
    }
    if !job.waits_for.is_empty() {
        let ids: Vec<_> = job.waits_for.iter().map(ToString::to_string).collect();
        facts.push(format!("waits for job {}", ids.join(", ")));
    }
    if let Some(secs) = job.waited_secs.filter(|_| job.state.is_waiting()) {
        facts.push(format!("has waited for {}", time(secs)));
    }
    if let Some(secs) = job.ran_secs {
        let verb = if job.finished { "ran" } else { "has run" };
        facts.push(format!("{verb} for {}", time(secs)));
    }
    if let Some(secs) = job.silent_secs.filter(|&s| s >= 60) {
        facts.push(format!("no output for {}", time(secs)));
    }
    if let Some(used) = job.used_gb {
        let least = if job.used_is_all { "" } else { "at least " };
        facts.push(format!(
            "uses {least}{} of {}",
            from_gb(used),
            from_gb(job.need_gb)
        ));
    }
    if let Some(kind) = &job.kind {
        facts.push(format!("kind: {kind}"));
    }
    if !job.shares.is_empty() {
        facts.push(format!("shares: {}", shares::show(&job.shares)));
    }
    if !facts.is_empty() {
        text += &format!("\n  {}", facts.join(", "));
    }
    text += &format!("\n  command: {}", in_one_line(&job.command));
    if let Some(load) = &job.load {
        text += &format!("\n  busy: {}", busy_now(load));
    }
    if let Some(load) = &job.load_of_run {
        text += &format!("\n  the whole machine meanwhile: {}", busy_then(load));
    }
    for left in &job.left_alone {
        text += &format!(
            "\n  left alone: process {} ({}): {}",
            left.ident.pid, left.name, left.why
        );
    }
    if !job.outside.is_empty() {
        let programs: Vec<_> = job
            .outside
            .iter()
            .map(|o| format!("{} {}", o.name, crate::core::units::size(o.mb)))
            .collect();
        text += &format!("\n  outside of the queue: {}", programs.join(", "));
    }
    for alarm in &job.alarms {
        text += &format!("\n  warning{}: {}", since(alarm), alarm.text);
    }
    for note in &job.notes {
        text += &format!("\n  note: {note}");
    }
    for advice in &job.advice {
        text += &format!("\n  {advice}");
    }
    text
}

/// The whole machine: which program does how much is not known.
fn busy_now(load: &LoadReply) -> String {
    let about = |pct: Option<f64>| pct.map_or("unknown".into(), |pct| format!("about {pct:.0}%"));
    format!(
        "CPU {}, GPU {}{} (the whole machine)",
        about(load.cpu_pct),
        about(load.gpu_pct),
        if load.gpu_by_macos { MACOS_SAYS } else { "" }
    )
}

const MACOS_SAYS: &str = " as macOS shows it, often too high";

/// What the whole machine was like during a run of so many seconds.
fn busy_then(load: &RunLoad) -> String {
    let one = |what: &str, busy: &Option<Busy>, how: &str| {
        let busy = busy.as_ref()?;
        Some(format!(
            "{what} about {:.0}% on average and {:.0}% at most{how}, read for {}",
            busy.mean_pct,
            busy.max_pct,
            time(busy.secs)
        ))
    };
    let parts = [
        one("CPU", &load.cpu, ""),
        one("GPU", &load.gpu, ""),
        one("GPU", &load.gpu_by_macos, MACOS_SAYS),
    ];
    let mut parts: Vec<_> = parts.into_iter().flatten().collect();
    if load.incomplete {
        let why = "incomplete, because the scheduler was started again meanwhile";
        parts.push(why.into());
    }
    parts.join("; ")
}

/// As a shell would need it.
fn quoted(word: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "-_./:=,+@%".contains(c);
    if !word.is_empty() && word.chars().all(is_plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Enough of the command to know it again.
fn in_one_line(command: &[String]) -> String {
    const MOST: usize = 100;
    let words: Vec<String> = command.iter().map(|word| quoted(word)).collect();
    let words = words.join(" ");
    let mut line: Vec<char> = words
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MOST + 1)
        .collect();
    if line.len() > MOST {
        line.truncate(MOST - 1);
        line.push('…');
    }
    line.into_iter().collect()
}

/// How long ago it began, unless that was just now.
fn since(alarm: &Alarm) -> String {
    let ms = SystemClock.wall_ms().saturating_sub(alarm.since);
    match u64::try_from(ms / 1_000) {
        Ok(secs) if secs >= 60 => format!(" (for {})", time(secs)),
        _ => String::new(),
    }
}

fn show_alarms<'a>(alarms: impl Iterator<Item = &'a Alarm>) {
    for alarm in alarms {
        let job = alarm.job.map_or(String::new(), |id| format!("job {id}: "));
        out!("warning{}: {job}{}", since(alarm), alarm.text);
    }
}

fn show_list(list: &ListReply) {
    // Those of a job are shown with the job, unless it is not shown at all.
    let jobs = || {
        list.running
            .iter()
            .chain(&list.queued)
            .chain(&list.finished)
    };
    let shown = |a: &&Alarm| a.job.is_some_and(|id| jobs().any(|j| j.job == id));
    show_alarms(list.alarms.iter().filter(|a| !shown(a)));
    if list.config.changed {
        out!("note: the configuration file has been changed, and `{NAME} reload` has not been run");
    }
    if jobs().next().is_none() {
        out!("no jobs");
    }
    for job in jobs() {
        out!("{}", describe(job));
    }
    let count = |states: &[State]| -> u64 {
        let counts = states.iter().filter_map(|s| list.totals.get(s.as_str()));
        counts.sum()
    };
    let queued = count(&[State::Queued, State::Requeued]);
    if queued > list.queued.len() as u64 {
        out!("jobs that wait: {queued} in all");
    }
    if let Some(longest) = &list.longest_waiting {
        out!(
            "job {} has waited longest, for {}, and {} that came later have started before it",
            longest.job,
            time(longest.waited_secs),
            longest.passed_over
        );
    }
    out!("order: {}", list.config.order.join(", then "));
}

fn not_reloaded() -> String {
    format!(" (the file has been changed, and `{NAME} reload` has not been run)")
}

fn show_machine(m: &MachineReply) {
    show_alarms(m.alarms.iter());
    let gb = |n: Option<f64>| n.map_or("unknown".into(), |n| format!("{n:.1} GB"));
    out!(
        "memory: {} of {} available, {} stay free, danger: {}",
        gb(m.available_gb),
        gb(Some(m.total_gb)),
        gb(Some(m.reserve_gb)),
        m.danger.as_deref().unwrap_or("unknown")
    );
    if let Some(closed) = &m.closed {
        out!("  {closed}");
    }
    out!(
        "GPU: {} of {} jobs ({}), using {} of {}",
        m.gpu.running,
        m.gpu.slots,
        m.gpu.why,
        gb(Some(m.gpu.used_gb)),
        gb(m.gpu.limit_gb)
    );
    out!("busy: {}", busy_now(&m.load));
    for (name, share) in &m.shares {
        let jobs: Vec<_> = share.jobs.iter().map(ToString::to_string).collect();
        let jobs = match jobs.len() {
            0 => String::new(),
            1 => format!(" (job {})", jobs[0]),
            _ => format!(" (jobs {})", jobs.join(", ")),
        };
        out!(
            "share {name}: {} of {} taken{jobs}",
            share.taken,
            share.total
        );
    }
    out!("disk: {} free", gb(m.disk_free_gb));
    for of in &m.advice {
        for advice in &of.advice {
            out!("kind {} (job {}): {advice}", of.kind, of.job);
        }
    }
    out!(
        "order: {}{}",
        m.config.order.join(", then "),
        if m.config.changed {
            not_reloaded()
        } else {
            String::new()
        }
    );
}

fn show_settings(all: &SettingsReply) {
    all.notes.iter().for_each(|note| out!("note: {note}"));
    // As it can stand in the file.
    let shown = |value: &Value| match value {
        Value::Object(folders) if folders.is_empty() => "none".into(),
        Value::Object(folders) => {
            let lines = folders.iter().map(|(folder, level)| {
                let folder = Value::from(folder.as_str());
                format!("{folder} = {level}")
            });
            lines.collect::<Vec<_>>().join(", ")
        }
        value => value.to_string(),
    };
    for one in &all.settings {
        let from = match (one.from, &one.default) {
            (Source::Default, _) => "default".into(),
            (Source::File, Some(default)) => format!("from the file, default {}", shown(default)),
            (Source::File, None) => "from the file".into(),
        };
        let now = one.now.as_ref();
        let now = now.map_or(String::new(), |now| {
            format!("; at the moment {}", shown(now))
        });
        out!("{:<25} {:<18} {from}{now}", one.name, shown(&one.value));
    }
    out!(
        "file: {}{}",
        all.file,
        if all.changed {
            not_reloaded()
        } else {
            String::new()
        }
    );
}

fn show(reply: Reply, json: bool) -> Result<i32, Failure> {
    match reply {
        reply @ (Reply::Job(_)
        | Reply::List(_)
        | Reply::Machine(_)
        | Reply::Settings(_)
        | Reply::Done(_))
            if json =>
        {
            if let Ok(line) = client::plain(&reply) {
                let _ = io::stdout().write_all(&line);
            }
        }
        Reply::Job(job) => {
            out!("{}", describe(&job));
            if let Some(log) = job.log.as_ref().filter(|_| job.finished) {
                out!("output: {log}");
                job.last_lines.iter().for_each(|line| out!("  {line}"));
            }
        }
        Reply::List(list) => show_list(&list),
        Reply::Machine(machine) => show_machine(&machine),
        Reply::Settings(settings) => show_settings(&settings),
        Reply::Done(done) => {
            out!("{}", done.message);
            done.hints.iter().for_each(|hint| out!("note: {hint}"));
        }
        Reply::Error(error) => return Err(error.into()),
        Reply::Received { .. } => {
            return Err(ErrorReply::new(
                "daemon_down",
                "the scheduler gave no answer",
                "try again",
            )
            .into());
        }
    }
    Ok(0)
}
