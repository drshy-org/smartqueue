//! The interface for other programs: the Model Context Protocol over standard
//! input and output, one JSON message per line. Each tool passes a request on, as the
//! command line does, and answers with the same JSON as `--json`.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::client::{self, answer};
use crate::config::{remind_secs, whole_mb};
use crate::core::model::{JobId, Level, State};
use crate::core::shares::Shares;
use crate::files::Environment;
use crate::mac::sys;
use crate::name::{NAME, VERSION};
use crate::paths::Home;
use crate::proto::{ErrorReply, MAX_REQUEST, Reply, Request, Submit};
use crate::sched::Retry;

/// The tools are so plain that they mean the same in all of these.
const PROTOCOLS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const WAIT_SECS: f64 = 50.0;
const LONGEST_WAIT_SECS: f64 = 600.0;
/// So soon does a wait notice that nobody waits for it any more.
const SLICE: Duration = Duration::from_secs(5);
/// Twice, because a request may be longer here than on its way on.
const TOO_LARGE: &str = "the message is larger than 2 MB";
/// Up to here it is read all the same, to find out whom to tell.
const LONGEST_LINE: u64 = 64 << 20;

const INSTRUCTIONS: &str = "\
A queue for the heavy commands on this Mac. It starts as many as there is memory for. \
Use it for whatever takes gigabytes of memory, computes on the GPU or runs for long, such as big builds, long tests and training a model. Run small commands yourself as usual.

1. `submit` the command. `need_gb` is the most it will use at any time, GPU memory included. `can_stop` says whether it may be stopped half-way and run again from the start without harm. Always send a `request_id` of your own: the same id twice runs the job once. So take a new one for each new piece of work, even if the command is the same, and the old one only if you do not know whether your request has arrived.
2. `wait` for it, again and again, until `finished` is true. Use its output only if `state` is `succeeded`.
3. `queued` and `requeued` mean that it runs by itself as soon as there is room. Do not submit it again. `reason` says what is going on.

If a job needs the result of another, submit it after the first has succeeded. If SMARTQUEUE_JOB is set you are inside of a job already: run the command directly.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitArgs {
    command: Vec<String>,
    cwd: String,
    need_gb: f64,
    can_stop: bool,
    uses_gpu: bool,
    #[serde(default)]
    shares: Shares,
    kind: Option<String>,
    stop_above_gb: Option<f64>,
    remind_after: Option<String>,
    level: Option<Level>,
    request_id: Option<String>,
    #[serde(default)]
    env: Environment,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobArgs {
    job: JobId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    state: Option<State>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    job: JobId,
    timeout_secs: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelArgs {
    job: JobId,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetryArgs {
    job: JobId,
    seen_attempt: Option<u32>,
    need_gb: Option<f64>,
    stop_above_gb: Option<f64>,
    #[serde(default)]
    shares: Shares,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogsArgs {
    job: JobId,
    attempt: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

fn tools() -> Value {
    let job = json!({"type": "integer", "minimum": 1, "description": "the number of the job"});
    let only_job = json!({"type": "object", "properties": {"job": job}, "required": ["job"], "additionalProperties": false});
    let gb = |text: &str| json!({"type": "number", "exclusiveMinimum": 0, "description": text});
    let shares = |least: u32, text: &str| json!({"type": "object", "additionalProperties": {"type": "integer", "minimum": least}, "description": text});
    let tool = |name: &str, text: &str, reads: bool, schema: Value| {
        json!({"name": name, "description": text, "inputSchema": schema,
               "annotations": {"readOnlyHint": reads, "destructiveHint": name == "cancel" || name == "submit"}})
    };
    json!([
        tool(
            "submit",
            "Put a command in line. Returns at once with its number, its state and the reason. The job gets no input and runs without a sandbox. Its environment is the one that this server was started with, which may lack variables of your shell: pass whatever it needs in `env`, and name programs by their full path.",
            false,
            json!({
            "type": "object",
            "properties": {
                "command": {"type": "array", "items": {"type": "string"}, "minItems": 1,
                    "description": "program and arguments; there is no shell unless you name one, as in [\"/bin/zsh\", \"-c\", \"...\"]"},
                "cwd": {"type": "string", "description": "the folder to run it in, as an absolute path"},
                "need_gb": gb("the most memory that it will use at any time, GPU memory included"),
                "can_stop": {"type": "boolean", "description": "whether it may be stopped half-way and run again from the start without harm"},
                "uses_gpu": {"type": "boolean", "description": "whether it computes on the GPU, such as MLX or PyTorch"},
                "shares": shares(1, "how much it takes of things that are limited, by name, such as {\"gpu\": 30}. `gpu` is always there, usually out of 100; with uses_gpu it is 50 if left out. Jobs run at the same time as long as their shares fit. `machine` shows all names"),
                "kind": {"type": "string", "description": "a word for jobs that do the same work, so that their runs can be compared; it changes nothing else"},
                "stop_above_gb": gb("stop it if it uses more than this, and do not run it again; needs can_stop. A quarter above need_gb is a good start"),
                "remind_after": {"type": "string", "description": "warn in the answers if it runs longer than this, such as 30m or 2h"},
                "level": {"type": "string", "enum": ["urgent", "high", "normal", "low"], "description": "normal if left out"},
                "request_id": {"type": "string", "description": "your own name for this request, new for each piece of work; sending the same one again never starts anything, but answers with the job that it belongs to"},
                "env": {"type": "object", "additionalProperties": {"type": "string"}, "description": "environment variables to add or change"}
            },
            "required": ["command", "cwd", "need_gb", "can_stop", "uses_gpu"],
            "additionalProperties": false})
        ),
        tool(
            "status",
            "The state of one job and the reason for it.",
            true,
            only_job
        ),
        tool(
            "list",
            "What runs, what waits, what has finished lately, and warnings.",
            true,
            json!({
            "type": "object",
            "properties": {
                "state": {"type": "string", "enum": State::ALL.iter().map(|s| s.as_str()).collect::<Vec<_>>(), "description": "only these"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "how many waiting and finished ones; 20 if left out"}
            },
            "additionalProperties": false})
        ),
        tool(
            "wait",
            "Wait until a job has finished. If it has not by then, the answer says so: call it again.",
            true,
            json!({
            "type": "object",
            "properties": {
                "job": job,
                "timeout_secs": {"type": "number", "minimum": 0, "maximum": LONGEST_WAIT_SECS, "description": "50 if left out"}
            },
            "required": ["job"], "additionalProperties": false})
        ),
        tool(
            "cancel",
            "Stop a job, or take it out of the line. It is asked to end first.",
            false,
            json!({
            "type": "object",
            "properties": {
                "job": job,
                "force": {"type": "boolean", "description": "end a GPU job by force if it has not ended after 10 seconds. That can bring the whole machine down"}
            },
            "required": ["job"], "additionalProperties": false})
        ),
        tool(
            "retry",
            "Run a job again that has finished without success.",
            false,
            json!({
            "type": "object",
            "properties": {
                "job": job,
                "seen_attempt": {"type": "integer", "minimum": 0, "description": "the `attempt` that you have seen fail; if there has been a later one, nothing is started"},
                "need_gb": gb("another amount of memory"),
                "stop_above_gb": gb("another limit"),
                "shares": shares(0, "other shares; those that are not named stay as they are, and 0 takes one away")
            },
            "required": ["job"], "additionalProperties": false})
        ),
        tool(
            "logs",
            "Where the output of a job is, and its last lines.",
            true,
            json!({
            "type": "object",
            "properties": {"job": job, "attempt": {"type": "integer", "minimum": 1, "description": "the latest one if left out"}},
            "required": ["job"], "additionalProperties": false})
        ),
        tool(
            "machine",
            "Memory, disk and GPU as the queue sees them, how busy the whole machine is, and warnings.",
            true,
            json!({
            "type": "object", "properties": {}, "additionalProperties": false})
        ),
    ])
}

/// Everybody whose answer is still to come, by the id of the request.
type Pending = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Server {
    home: Home,
    /// Who submits. All jobs of one session take turns as one.
    session: Mutex<String>,
    pending: Pending,
}

/// Answer until nobody asks any more.
pub fn serve(home: Home) -> io::Result<()> {
    let server = Arc::new(Server {
        home,
        session: Mutex::new(session("mcp")),
        pending: Arc::default(),
    });
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if io::Read::take(&mut input, LONGEST_LINE).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if line.len() as u64 == LONGEST_LINE && !line.ends_with(b"\n") {
            // What comes later still counts, so look for the end of this one.
            while !line.is_empty() && !line.ends_with(b"\n") {
                line.clear();
                io::Read::take(&mut input, LONGEST_LINE).read_until(b'\n', &mut line)?;
            }
            say(&failure(&Value::Null, -32600, TOO_LARGE));
            continue;
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        let is_too_large = line.len() as u64 > 2 * MAX_REQUEST;
        match serde_json::from_slice::<Value>(&line) {
            Ok(message) if is_too_large => {
                for id in who_asks(&message) {
                    say(&failure(id, -32600, TOO_LARGE));
                }
            }
            Ok(Value::Array(all)) if !all.is_empty() => {
                all.into_iter().for_each(|message| server.hear(message));
            }
            Ok(message) => server.hear(message),
            Err(error) => say(&failure(&Value::Null, -32700, &error.to_string())),
        }
    }
}

/// Whom an answer to all of this has to go to.
fn who_asks(message: &Value) -> Vec<&Value> {
    let all = message.as_array().map_or(&[][..], Vec::as_slice);
    let ids: Vec<&Value> = all.iter().filter_map(|one| one.get("id")).collect();
    if ids.is_empty() {
        // `null` if it says nothing about that.
        return vec![&message["id"]];
    }
    ids
}

fn session(client: &str) -> String {
    let client: String = client
        .chars()
        .filter(|c| !c.is_control())
        .take(40)
        .collect();
    format!("{client} {}", &sys::random_id()[..8])
}

/// One line, all at once: several threads may have something to say.
fn say(message: &Value) {
    let mut line = message.to_string();
    line.push('\n');
    let mut out = io::stdout().lock();
    // If nobody listens any more, the input ends as well.
    let _ = out.write_all(line.as_bytes()).and_then(|()| out.flush());
}

fn result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn failure(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

impl Server {
    fn hear(self: &Arc<Self>, message: Value) {
        if !message.is_object() {
            return say(&failure(&Value::Null, -32600, "this is no request"));
        }
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
            if method == "notifications/cancelled"
                && let Some(flag) = lock(&self.pending).get(&params["requestId"].to_string())
            {
                flag.store(true, Ordering::Relaxed);
            }
            return;
        };
        match method.as_str() {
            "initialize" => say(&result(&id, self.begin(&params))),
            "ping" => say(&result(&id, json!({}))),
            "tools/list" => say(&result(&id, json!({"tools": tools()}))),
            "tools/call" => self.call(id, params),
            // An answer to something that we have never asked.
            "" if message.get("result").is_some() || message.get("error").is_some() => {}
            "" => say(&failure(&id, -32600, "there is no method")),
            other => say(&failure(&id, -32601, &format!("unknown method {other}"))),
        }
    }

    fn begin(&self, params: &Value) -> Value {
        if let Some(name) = params["clientInfo"]["name"].as_str() {
            *lock(&self.session) = session(name);
        }
        let asked = params["protocolVersion"].as_str().unwrap_or_default();
        let version = PROTOCOLS.iter().find(|&&p| p == asked);
        json!({
            "protocolVersion": version.unwrap_or(&PROTOCOLS[0]),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": NAME, "version": VERSION},
            "instructions": INSTRUCTIONS,
        })
    }

    /// In a thread of its own, because a wait may take minutes.
    fn call(self: &Arc<Self>, id: Value, params: Value) {
        let key = id.to_string();
        let gone = Arc::new(AtomicBool::new(false));
        lock(&self.pending).insert(key.clone(), gone.clone());
        let server = self.clone();
        let started = {
            let (id, key) = (id.clone(), key.clone());
            thread::Builder::new().name("call".into()).spawn(move || {
                // In time: nothing has happened yet, and nothing will.
                let said =
                    (!gone.load(Ordering::Relaxed)).then(|| server.answer(&id, &params, &gone));
                lock(&server.pending).remove(&key);
                // What has been done is not undone, so whoever wanted to stop
                // it has to hear that. Nobody needs the end of a wait.
                let is_wait = params["name"] == "wait";
                if let Some(said) = said
                    && !(is_wait && gone.load(Ordering::Relaxed))
                {
                    say(&said);
                }
            })
        };
        if let Err(error) = started {
            lock(&self.pending).remove(&key);
            say(&failure(&id, -32603, &error.to_string()));
        }
    }

    fn answer(&self, id: &Value, params: &Value, gone: &AtomicBool) -> Value {
        let name = params["name"].as_str().unwrap_or_default();
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(args) => args.clone(),
        };
        let Some(reply) = self.tool(name, args, gone) else {
            return failure(id, -32602, &format!("unknown tool {name}"));
        };
        let failed = reply.is_err();
        let text = client::plain(&reply.unwrap_or_else(Reply::Error)).unwrap_or_default();
        let text = String::from_utf8_lossy(text.trim_ascii_end());
        result(
            id,
            json!({"content": [{"type": "text", "text": text}], "isError": failed}),
        )
    }

    fn tool(
        &self,
        name: &str,
        args: Value,
        gone: &AtomicBool,
    ) -> Option<Result<Reply, ErrorReply>> {
        let ask = |request: Result<Request, ErrorReply>| answer(&self.home, request?, None);
        let who = || lock(&self.session).clone();
        Some(match name {
            "submit" => read(args).and_then(|args| self.submit(args)),
            "status" => ask(read(args).map(|JobArgs { job }| Request::Status { job })),
            "list" => {
                ask(read(args).map(|ListArgs { state, limit }| Request::List { state, limit }))
            }
            "wait" => read(args).and_then(|args| self.wait(&args, gone)),
            "cancel" => ask(read(args).map(|CancelArgs { job, force }| Request::Cancel {
                job,
                who: who(),
                force,
            })),
            "retry" => ask(read(args).and_then(|args: RetryArgs| {
                let wish = Retry {
                    need_mb: args.need_gb.map(|gb| mb(gb, "need_gb")).transpose()?,
                    stop_mb: args
                        .stop_above_gb
                        .map(|gb| mb(gb, "stop_above_gb"))
                        .transpose()?,
                    shares: args.shares,
                    seen: args.seen_attempt,
                };
                Ok(Request::retry(args.job, wish))
            })),
            "logs" => read(args)
                .and_then(|LogsArgs { job, attempt }| client::logs(&self.home, job, attempt)),
            "machine" => ask(read(args).map(|NoArgs {}| Request::Machine {})),
            _ => return None,
        })
    }

    fn submit(&self, args: SubmitArgs) -> Result<Reply, ErrorReply> {
        if !Path::new(&args.cwd).is_absolute() {
            return Err(ErrorReply::bad_value("cwd must be an absolute path"));
        }
        let remind_secs = match &args.remind_after {
            Some(text) => Some(remind_secs(text).ok_or_else(|| {
                ErrorReply::bad_value("remind_after takes a time such as 30m or 2h")
            })?),
            None => None,
        };
        let (mut env, left_out) = client::environment();
        env.extend(args.env);
        let submit = Submit {
            command: args.command,
            cwd: args.cwd,
            need_mb: mb(args.need_gb, "need_gb")?,
            stop_mb: args
                .stop_above_gb
                .map(|gb| mb(gb, "stop_above_gb"))
                .transpose()?,
            remind_secs,
            level: args.level.unwrap_or(Level::Normal),
            can_stop: args.can_stop,
            uses_gpu: args.uses_gpu,
            shares: args.shares,
            kind: args.kind,
            request_id: args.request_id.unwrap_or_else(sys::random_id),
            submitted_by: lock(&self.session).clone(),
            env,
            folder_is_gone: false,
        };
        client::submit(&self.home, submit, &left_out)
    }

    fn wait(&self, args: &WaitArgs, gone: &AtomicBool) -> Result<Reply, ErrorReply> {
        client::may_wait()?;
        let secs = args.timeout_secs.unwrap_or(WAIT_SECS);
        let limit = Duration::try_from_secs_f64(secs.min(LONGEST_WAIT_SECS))
            .map_err(|_| ErrorReply::bad_value("timeout_secs takes seconds"))?;
        client::wait(&self.home, args.job, Some(limit), Some(SLICE), || {
            gone.load(Ordering::Relaxed)
        })
    }
}

fn read<T: DeserializeOwned>(args: Value) -> Result<T, ErrorReply> {
    serde_json::from_value(args).map_err(|error| {
        let what = error.to_string();
        if what.starts_with("missing field") {
            ErrorReply::missing_field(what)
        } else {
            ErrorReply::bad_value(what)
        }
    })
}

fn mb(gb: f64, name: &str) -> Result<u64, ErrorReply> {
    whole_mb(gb * 1024.0)
        .ok_or_else(|| ErrorReply::bad_value(format!("{name} takes a number of GB above 0")))
}
