//! Asking the scheduler something, for the command line and for `mcp`. Both say
//! the same because both get it from here.

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::core::model::JobId;
use crate::core::reconcile::Paper;
use crate::core::units::time;
use crate::files::Environment;
use crate::load;
use crate::mac::clock::SystemClock;
use crate::mac::{disk, proc};
use crate::name::{HOME_ENV, NAME, VERSION};
use crate::paths::Home;
use crate::ports::Clock;
use crate::proto::{
    Envelope, ErrorReply, JobReply, LoadReply, MAX_REQUEST, Reply, Request, Submit,
};
use crate::settings;

/// The version of the scheduler that has answered, if it is not ours.
pub static OTHER_VERSION: OnceLock<String> = OnceLock::new();

const LAST_LINES: usize = 10;
/// More than this is not read for the last lines, however long they are.
const TAIL_BYTES: u64 = 8192;
/// So long a `wait` goes on without a scheduler. It is away for a moment
/// whenever a new version takes its place. If that one does not work, `setup`
/// brings back the old one after two minutes.
const AWAY: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 180 });
/// What is said while there is none, or while it cannot use its ledger yet.
const AWAY_CODES: [&str; 4] = ["daemon_down", "starting", "cannot_save", "disk_slow"];
/// It does not run, or it cannot work yet.
const NOT_THERE: [&str; 4] = ["daemon_down", "starting", "cannot_save", "daemon_too_old"];
/// So long a scheduler takes to confirm a request at most.
const CONFIRM: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });
/// Whoever waits without a limit looks so often whether the scheduler still moves.
/// One that stands still does not hang up.
const LOOK: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });

/// When anything of ours was last written, in words.
fn last_sign(home: &Home) -> Option<String> {
    let mut paths = vec![home.ledger(), home.ledger().with_extension("db-wal")];
    let logs = std::fs::read_dir(home.logs());
    paths.extend(logs.into_iter().flatten().flatten().map(|item| item.path()));
    let changed = |path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let last = paths.into_iter().filter_map(changed).max()?;
    Some(time(last.elapsed().unwrap_or_default().as_secs()))
}

fn unreachable(home: &Home, error: &io::Error) -> ErrorReply {
    match error.kind() {
        io::ErrorKind::PermissionDenied => ErrorReply::new(
            "blocked",
            "the connection was blocked, so it is unknown whether the scheduler is running",
            "this usually means a sandbox: use the tools of the MCP server instead, or allow the program to run outside of it",
        ),
        io::ErrorKind::InvalidData => ErrorReply::new(
            "not_understood",
            format!(
                "the answer of the scheduler makes no sense to this version, {VERSION}: {error}"
            ),
            &format!(
                "install the newer version of both, and run its `{NAME} setup`; whatever you submit again needs the same request id"
            ),
        ),
        _ => {
            let Some(ago) = last_sign(home) else {
                return ErrorReply::new(
                    "daemon_down",
                    format!("no scheduler is installed in {}", home.root().display()),
                    &format!("run `{NAME} setup` first"),
                );
            };
            let is_full = disk::space(home.root()).is_ok_and(|s| s.free_mb < 5);
            ErrorReply::new(
                "daemon_down",
                format!(
                    "the scheduler does not answer: {error}; it last wrote something {ago} ago"
                ),
                if is_full {
                    "the disk is full: delete something, and it answers again by itself"
                } else {
                    "try again in a few seconds; whatever you submit again needs the same request id"
                },
            )
        }
    }
}

/// Send one request. The daemon confirms it soon; `patience` is how
/// long the answer itself may take after that, `Some(None)` being as long as
/// there is a scheduler that moves.
pub fn ask(
    home: &Home,
    request: Request,
    patience: Option<Option<Duration>>,
) -> Result<Reply, ErrorReply> {
    let mut version = None;
    let result = ask_and_note(home, request, patience, &mut version);
    version.into_iter().for_each(note_version);
    result
}

fn note_version(version: String) {
    if version != VERSION {
        let _ = OTHER_VERSION.set(version);
    }
}

/// `heard`: the version of the scheduler that has confirmed the request.
fn ask_and_note(
    home: &Home,
    request: Request,
    patience: Option<Option<Duration>>,
    heard: &mut Option<String>,
) -> Result<Reply, ErrorReply> {
    let failed = |e: io::Error| unreachable(home, &e);
    let request = disk::to_json(&Envelope::new(request)).map_err(failed)?;
    if request.len() as u64 > MAX_REQUEST {
        return Err(ErrorReply::too_big());
    }
    let mut stream = UnixStream::connect(home.socket()).map_err(failed)?;
    stream.set_read_timeout(Some(CONFIRM)).map_err(failed)?;
    stream.set_write_timeout(Some(CONFIRM)).map_err(failed)?;
    let written = stream.write_all(&request);
    let mut reader = BufReader::new(stream);
    // Whoever hangs up in the middle may have said why.
    let mut reply = match (read_reply(&mut reader, || false), written) {
        (Ok(reply), _) => reply,
        (Err(_), Err(error)) | (Err(error), Ok(())) => return Err(failed(error)),
    };
    if let Reply::Received { version } = reply {
        *heard = Some(version);
        let limit = match patience {
            None => Some(Duration::from_secs(30)),
            Some(None) => None,
            Some(Some(limit)) => Some(limit.saturating_add(CONFIRM)),
        };
        // macOS refuses this once the other side has hung up. Then the answer
        // is here already and there is nothing to wait for.
        match (reader.get_ref()).set_read_timeout(limit.or(Some(LOOK))) {
            Err(error) if error.kind() != io::ErrorKind::InvalidInput => return Err(failed(error)),
            _ => {}
        }
        let goes_on = || limit.is_none() && moves(home);
        reply = read_reply(&mut reader, goes_on).map_err(failed)?;
    }
    match reply {
        Reply::Error(error) => Err(error),
        reply => Ok(reply),
    }
}

/// Does whoever listens there react at all? This is not a request, and every
/// version says so at once, without troubling the thread that looks after the jobs.
fn moves(home: &Home) -> bool {
    let ask = || {
        let mut stream = UnixStream::connect(home.socket())?;
        stream.set_read_timeout(Some(CONFIRM))?;
        stream.set_write_timeout(Some(CONFIRM))?;
        stream.write_all(b"{}\n")?;
        // It may also hang up without a word if it has too much to do.
        stream.read(&mut [0])
    };
    ask().is_ok()
}

/// `goes_on`: asked whenever nothing has come for as long as the stream allows.
fn read_reply(reader: &mut impl BufRead, goes_on: impl Fn() -> bool) -> io::Result<Reply> {
    let mut line = Vec::new();
    while let Err(error) = reader.read_until(b'\n', &mut line) {
        let is_late = matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        );
        if !(is_late && goes_on()) {
            return Err(error);
        }
    }
    if !line.ends_with(b"\n") {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "it hung up"));
    }
    serde_json::from_slice(&line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Ask, and add what only a look at the logs can tell.
pub fn answer(
    home: &Home,
    request: Request,
    patience: Option<Option<Duration>>,
) -> Result<Reply, ErrorReply> {
    ask(home, request, patience).map(with_logs).map(with_load)
}

/// Every setting that counts. If there is no scheduler to say it, the files do.
pub fn settings(home: &Home) -> Result<Reply, ErrorReply> {
    let error = match ask(home, Request::Settings {}, None) {
        Err(error) if NOT_THERE.contains(&error.code.as_str()) => error,
        // The question is newer than the scheduler, and the usual advice is for
        // the opposite.
        Err(error) if error.code == "version_mismatch" => {
            return Err(ErrorReply::new(
                "version_mismatch",
                error.message,
                &format!("it cannot say that yet; `{NAME} setup` puts this version in its place"),
            ));
        }
        answer => return answer,
    };
    let machine = settings::this_machine(home).ok();
    let found = machine.and_then(|m| settings::from_files(home, &m, &error.message));
    found.map_or(Err(error), |reply| Ok(Reply::Settings(Box::new(reply))))
}

/// The scheduler looks only while something runs. Otherwise we do, which takes
/// a second.
fn with_load(mut reply: Reply) -> Reply {
    if let Reply::Machine(machine) = &mut reply
        && machine.load.at.is_none()
        && let Ok(program) = std::env::current_exe()
        && let Some(sample) = load::next_second(&program)
    {
        machine.load = LoadReply::new(&sample, SystemClock.wall_ms());
    }
    reply
}

fn with_logs(mut reply: Reply) -> Reply {
    match &mut reply {
        Reply::Job(job) => look_at_log(job),
        Reply::List(list) => list.running.iter_mut().for_each(look_at_log),
        _ => {}
    }
    reply
}

/// Wait until a job has finished, or for as long as `limit`. If the scheduler
/// goes away meanwhile, or stands still while there is no `limit`, it is asked
/// again for a while, or the one that comes after it. After every `slice` we look
/// whether anybody still wants to know.
pub fn wait(
    home: &Home,
    job: JobId,
    limit: Option<Duration>,
    slice: Option<Duration>,
    nobody_cares: impl Fn() -> bool,
) -> Result<Reply, ErrorReply> {
    let begun_ms = SystemClock.elapsed_ms();
    let time_left = || {
        let waited = Duration::from_millis(SystemClock.elapsed_ms().saturating_sub(begun_ms));
        limit.map(|limit| limit.saturating_sub(waited))
    };
    let meant = request_of(home, job);
    let mut last_heard: Option<Instant> = None;
    let mut was_away = false;
    loop {
        let left = time_left();
        let now = left.into_iter().chain(slice).min();
        let request = Request::Wait {
            job,
            timeout_ms: now.map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
        };
        let mut version = None;
        let asked = Instant::now();
        let result = ask_and_note(home, request, Some(now), &mut version);
        let is_last = time_left() == Some(Duration::ZERO) || nobody_cares();
        if let Some(version) = version {
            // Whoever takes over later is another version for a good reason.
            if last_heard.is_none() {
                note_version(version);
            }
            // One that hangs up every time does not count as being there.
            if last_heard.is_none() || asked.elapsed() > Duration::from_secs(1) {
                last_heard = Some(Instant::now());
            }
        }
        match result {
            Ok(Reply::Job(job)) if !job.finished && now != left && !is_last => {}
            Err(error)
                if AWAY_CODES.contains(&error.code.as_str())
                    && last_heard.is_some_and(|at| at.elapsed() < AWAY)
                    && home.root().exists()
                    && !is_last =>
            {
                was_away = true;
                thread::sleep(Duration::from_millis(200));
            }
            // It may have been replaced since we have last looked.
            Ok(Reply::Job(_)) if was_away => {
                is_still(meant.as_ref(), home, job)?;
                return result.map(with_logs);
            }
            result => return result.map(with_logs),
        }
        if was_away {
            is_still(meant.as_ref(), home, job)?;
        }
    }
}

/// What tells a job from one with the same number in another ledger.
fn request_of(home: &Home, job: JobId) -> Option<String> {
    #[derive(Deserialize)]
    struct Spec {
        request_id: String,
    }
    match disk::read_json::<Spec>(&home.job(job).spec()) {
        Ok(Paper::Read(spec)) => Some(spec.request_id),
        _ => None,
    }
}

/// Is this number the job that was meant, as far as we can tell?
fn is_still(meant: Option<&String>, home: &Home, job: JobId) -> Result<(), ErrorReply> {
    let found = request_of(home, job);
    if meant.is_none() || found.is_none() || meant == found.as_ref() {
        return Ok(());
    }
    Err(ErrorReply::new(
        "another_ledger",
        format!("the ledger was replaced meanwhile, and job {job} is another one now"),
        "how the one that was waited for has ended is not known",
    ))
}

/// `left_out`: what [`environment`] could not take over.
pub fn submit(home: &Home, submit: Submit, left_out: &[String]) -> Result<Reply, ErrorReply> {
    let request_id = submit.request_id.clone();
    let mut reply =
        answer(home, Request::Submit(Box::new(submit)), None).map_err(|error| ErrorReply {
            // Without it a second try could run the job twice.
            message: format!("{} [request id {request_id}]", error.message),
            ..error
        })?;
    if let Reply::Job(job) = &mut reply
        && !left_out.is_empty()
    {
        job.notes.push(format!(
            "it runs without these environment variables, because they are not valid UTF-8: {}",
            left_out.join(", ")
        ));
    }
    Ok(reply)
}

/// Our own environment, for the job, and the names of those variables that
/// cannot be passed on.
pub fn environment() -> (Environment, Vec<String>) {
    let mut env = Environment::new();
    let mut left_out = Vec::new();
    for (key, value) in std::env::vars_os() {
        match (key.into_string(), value.into_string()) {
            (Ok(key), Ok(value)) => drop(env.insert(key, value)),
            (Ok(key), _) => left_out.push(key),
            (Err(key), _) => left_out.push(key.to_string_lossy().into_owned()),
        }
    }
    env.remove(HOME_ENV);
    (env, left_out)
}

/// Fails if we are part of a job.
pub fn may_wait() -> Result<(), ErrorReply> {
    if !proc::are_in_a_job() {
        return Ok(());
    }
    Err(ErrorReply::new(
        "nested_wait",
        "a job must not wait for another job: it holds memory the other may need",
        "submit both separately and wait outside of any job",
    ))
}

/// Where the output of a job is, and its last lines. `run`: not the latest one.
pub fn logs(home: &Home, job: JobId, run: Option<u32>) -> Result<Reply, ErrorReply> {
    let mut reply = ask(home, Request::Status { job }, None)?;
    if let Reply::Job(job) = &mut reply {
        if let Some(run) = run {
            if run == 0 || run > job.attempt {
                return Err(ErrorReply::bad_value(format!(
                    "job {} has no run {run}, the last one is {}",
                    job.job, job.attempt
                )));
            }
            job.log = Some(home.job(job.job).log(run).to_string_lossy().into_owned());
        }
        if is_deleted(job) {
            return Err(ErrorReply::new(
                "log_cleaned",
                format!("this log of job {} {DELETED}", job.job),
                "how the job has ended is still known, see `status`",
            ));
        }
        // Here they are only about the log.
        job.notes.clear();
        read_end(job);
    }
    Ok(reply)
}

const DELETED: &str = "has been deleted, see `log_keep` and `log_total` in the settings";

/// Without this it would look as if the job had said nothing.
fn is_deleted(job: &JobReply) -> bool {
    let is_there = |log: &String| Path::new(log).try_exists().unwrap_or(true);
    // Whoever has never run has no log.
    let is_old = job.finished && job.ran_secs.is_some();
    is_old && !job.log.as_ref().is_none_or(is_there)
}

fn read_end(job: &mut JobReply) {
    match job.log.as_ref().map(|log| last_lines(Path::new(log))) {
        Some(Ok(lines)) => job.last_lines = lines,
        Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => {
            job.notes.push(format!("its log cannot be read: {error}"));
        }
        _ => {}
    }
}

/// The plain answer: what `--json` shows and what `mcp` answers.
pub fn plain(reply: &Reply) -> io::Result<Vec<u8>> {
    match reply {
        Reply::Received { version } => disk::to_json(version),
        Reply::Job(job) => disk::to_json(job),
        Reply::List(list) => disk::to_json(list),
        Reply::Machine(machine) => disk::to_json(machine),
        Reply::Settings(settings) => disk::to_json(settings),
        Reply::Done(done) => disk::to_json(done),
        Reply::Error(error) => disk::to_json(error),
    }
}

/// Add what only a look at the log can tell. The scheduler does not do this
/// itself, because a slow disk must not hold it up.
fn look_at_log(job: &mut JobReply) {
    let Some(log) = job.log.as_ref().map(Path::new) else {
        return;
    };
    if job.finished {
        if is_deleted(job) {
            job.notes.push(format!("its log {DELETED}"));
        }
        read_end(job);
    } else if job.used_gb.is_some() {
        let written = std::fs::metadata(log).and_then(|m| m.modified());
        let silent = written.ok().and_then(|t| t.elapsed().ok());
        job.silent_secs = silent.map(|d| d.as_secs());
    }
}

fn last_lines(log: &Path) -> io::Result<Vec<String>> {
    let mut file = std::fs::File::open(log)?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(TAIL_BYTES)))?;
    let mut data = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut data)?;
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<&str> = text.lines().collect();
    Ok(lines[lines.len().saturating_sub(LAST_LINES)..]
        .iter()
        .map(|line| (*line).to_owned())
        .collect())
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::mac::sys;

    struct Pretended {
        home: Home,
        folder: PathBuf,
    }

    impl Pretended {
        /// A scheduler that confirms every request and then says what
        /// `answers` has for it, the last of them again and again. See also
        /// [`STUCK`], [`FROZEN`] and [`LATE`].
        fn new(answers: Vec<String>) -> Self {
            let folder = std::env::temp_dir().join(format!("sq-c-{}", &sys::random_id()[..6]));
            let home = Home::new(folder.clone());
            std::fs::create_dir_all(home.job(2).root()).unwrap();
            let listener = UnixListener::bind(home.socket()).unwrap();
            let own = Pretended { home, folder };
            own.submitted_as("first");
            thread::spawn(move || {
                let (mut n, mut moves, mut open) = (0, true, Vec::new());
                loop {
                    let Ok((stream, _)) = listener.accept() else {
                        return;
                    };
                    let mut request = String::new();
                    let _ = BufReader::new(&stream).read_line(&mut request);
                    if request == "{}\n" {
                        if moves {
                            let _ = (&stream).write_all(error("version_mismatch").as_bytes());
                        } else {
                            open.push(stream);
                        }
                        continue;
                    }
                    let answer = answers[n.min(answers.len() - 1)].clone();
                    n += 1;
                    moves = ![STUCK, FROZEN].contains(&answer.as_str());
                    if answer != FROZEN {
                        let _ = (&stream).write_all(b"{\"received\":{\"version\":\"x\"}}\n");
                    }
                    if !moves {
                        open.push(stream);
                    } else if answer == LATE {
                        thread::spawn(move || {
                            let (first, rest) = LATE_ANSWER.split_at(20);
                            thread::sleep(AWAY * 2);
                            let _ = (&stream).write_all(first.as_bytes());
                            thread::sleep(AWAY);
                            let _ = (&stream).write_all(rest.as_bytes());
                        });
                    } else {
                        let _ = (&stream).write_all(answer.as_bytes());
                    }
                }
            });
            own
        }

        fn submitted_as(&self, request_id: &str) {
            let spec = json!({"ledger_id": "l", "job": 2, "request_id": request_id});
            std::fs::write(self.home.job(2).spec(), spec.to_string()).unwrap();
        }

        fn wait(&self) -> Result<Reply, ErrorReply> {
            wait(&self.home, 2, None, None, || false)
        }

        fn refused(&self) -> String {
            self.wait().unwrap_err().code
        }
    }

    /// It confirms the request, and then it stands still.
    const STUCK: &str = "stuck";
    /// It stands still already.
    const FROZEN: &str = "frozen";
    /// It moves, and the answer comes long after `AWAY`, in two pieces.
    const LATE: &str = "late";
    const LATE_ANSWER: &str = concat!(
        r#"{"error":{"code":"too_late_for_this","message":"","advice":""}}"#,
        "\n"
    );

    fn job(state: &str) -> String {
        let job = json!({
            "job": 2, "state": state, "finished": true, "reason": "", "command": ["true"],
            "cwd": "/", "submitted_by": "me", "level": "normal", "submitted_level": "normal",
            "need_gb": 1.0, "can_stop": true, "uses_gpu": false, "auto_stop": true,
            "passed_over": 0, "attempt": 1, "phase": null, "used_is_all": true, "peak_gb": 0.0,
            "exit_code": 0, "signal": null, "supervisor_pid": null, "processes": 0,
            "memory_stops": 0, "interruptions": 0, "log": null, "updated_at": 0,
        });
        format!("{}\n", json!({"job": job}))
    }

    fn error(code: &str) -> String {
        let error = json!({"code": code, "message": "", "advice": ""});
        format!("{}\n", json!({"error": error}))
    }

    /// Hangs up at once, or in the middle of the answer.
    #[test]
    fn a_wait_asks_the_next_scheduler() {
        let cut_off = job("succeeded")[..90].to_owned();
        let answers = vec![
            String::new(),
            cut_off,
            error("starting"),
            error("cannot_save"),
            job("succeeded"),
        ];
        let answer = Pretended::new(answers).wait();
        assert!(matches!(answer, Ok(Reply::Job(job)) if job.finished));
    }

    #[test]
    fn a_wait_does_not_ask_for_ever() {
        let begun = Instant::now();
        assert_eq!(Pretended::new(vec![String::new()]).refused(), "daemon_down");
        assert!(begun.elapsed() >= AWAY && begun.elapsed() < AWAY * 3);
    }

    /// Nobody hangs up then, so only the time tells.
    #[test]
    fn a_wait_notices_a_scheduler_that_stands_still() {
        let begun = Instant::now();
        let one = Pretended::new(vec![STUCK.into(), FROZEN.into()]);
        assert_eq!(one.refused(), "daemon_down");
        assert!(begun.elapsed() >= AWAY && begun.elapsed() < LOOK + CONFIRM + AWAY * 2);
        let begun = Instant::now();
        assert_eq!(Pretended::new(vec![FROZEN.into()]).refused(), "daemon_down");
        assert!(begun.elapsed() < CONFIRM * 2, "it has never been there");
    }

    /// However often that happens.
    #[test]
    fn a_wait_goes_on_if_the_scheduler_moves_again() {
        let mut answers: Vec<_> = [STUCK, FROZEN]
            .repeat(3)
            .into_iter()
            .map(str::to_owned)
            .collect();
        answers.push(job("succeeded"));
        let answer = Pretended::new(answers).wait();
        assert!(matches!(answer, Ok(Reply::Job(job)) if job.finished));
    }

    /// Much longer than a scheduler may be away, and without asking again.
    #[test]
    fn a_wait_lasts_as_long_as_the_job() {
        let begun = Instant::now();
        let one = Pretended::new(vec![LATE.into(), error("asked_again")]);
        assert_eq!(one.refused(), "too_late_for_this");
        assert!(begun.elapsed() >= AWAY * 3);
    }

    /// It would be the same the next time.
    #[test]
    fn an_answer_that_nobody_understands_ends_the_wait() {
        let one = Pretended::new(vec![job("a state of tomorrow")]);
        assert_eq!(one.refused(), "not_understood");
        let one = Pretended::new(vec![error("not_found")]);
        assert_eq!(one.refused(), "not_found");
    }

    /// The same number in another ledger.
    #[test]
    fn another_job_is_not_taken_for_the_one_that_was_meant() {
        for last in ["", &job("succeeded")] {
            let mut answers = vec![String::new(); 3];
            answers.push(last.to_owned());
            let one = Pretended::new(answers);
            thread::scope(|scope| {
                let waiting = scope.spawn(|| one.refused());
                thread::sleep(Duration::from_millis(300));
                one.submitted_as("second");
                assert_eq!(waiting.join().unwrap(), "another_ledger");
            });
        }
    }

    impl Drop for Pretended {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }
}
