//! `mcp` as another program uses it, such as an agent: over its standard input
//! and output.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::thread;
use std::time::Duration;

use common::Daemon;
use serde_json::{Value, json};

struct Agent {
    process: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Agent {
    fn new(daemon: &Daemon) -> Self {
        let mut process = daemon
            .command()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = process.stdin.take();
        let output = BufReader::new(process.stdout.take().unwrap());
        let mut agent = Agent {
            process,
            input,
            output,
        };
        let hello = agent.ask(
            "initialize",
            json!({"protocolVersion": "2025-03-26", "clientInfo": {"name": "me"}}),
        );
        assert_eq!(hello["result"]["protocolVersion"], "2025-03-26");
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(hello["result"]["serverInfo"]["version"], version);
        agent.say(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        agent
    }

    fn say(&mut self, message: &Value) {
        writeln!(self.input.as_mut().unwrap(), "{message}").unwrap();
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.say(&json!({"jsonrpc": "2.0", "id": "a", "method": method, "params": params}));
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(answer["id"], "a");
        answer
    }

    /// Whether it worked, and what the tool says.
    fn call(&mut self, tool: &str, arguments: Value) -> (bool, Value) {
        let answer = self.ask("tools/call", json!({"name": tool, "arguments": arguments}));
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        (
            answer["result"]["isError"] == false,
            serde_json::from_str(text).unwrap(),
        )
    }
}

#[test]
fn an_agent_submits_waits_and_reads_the_output() {
    let daemon = Daemon::new("agent");
    let mut agent = Agent::new(&daemon);
    let tools = agent.ask("tools/list", json!({}));
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 8);

    let mut job = json!({"command": ["/bin/sh", "-c", "echo $WORD; exit 3"], "cwd": daemon.folder,
        "need_gb": 0.01, "can_stop": true, "uses_gpu": false, "env": {"WORD": "hello"}});
    let (fine, answer) = agent.call("submit", job.clone());
    assert!(fine, "{answer}");
    let id = answer["job"].clone();
    let (fine, answer) = agent.call("wait", json!({"job": id}));
    assert!(fine && answer["finished"] == true, "{answer}");
    assert_eq!(
        (&answer["state"], &answer["exit_code"]),
        (&json!("failed"), &json!(3))
    );
    assert_eq!(answer["last_lines"], json!(["hello"]));
    let (_, there) = daemon.ask(&["status", &id.to_string()]);
    assert_eq!(answer, there, "the command line says the same");

    // What is left out is asked for, and what is not known is not ignored.
    job.as_object_mut().unwrap().remove("can_stop");
    let (fine, answer) = agent.call("submit", job.clone());
    assert!(!fine && answer["code"] == "missing_field", "{answer}");
    job["can_stop"] = json!(true);
    job["memory"] = json!(3);
    let (fine, answer) = agent.call("submit", job);
    assert!(!fine && answer["code"] == "bad_value", "{answer}");

    // Shares are an object with whole numbers.
    let mut job = json!({"command": ["/usr/bin/false"], "cwd": daemon.folder,
        "need_gb": 0.01, "can_stop": true, "uses_gpu": true, "shares": {"gpu": 30}});
    let (fine, answer) = agent.call("submit", job.clone());
    assert!(fine && answer["shares"] == json!({"gpu": 30}), "{answer}");
    let (fine, answer) = agent.call("wait", json!({"job": answer["job"]}));
    assert!(fine && answer["state"] == "failed", "{answer}");
    let again = json!({"job": answer["job"], "shares": {"gpu": 20}});
    let (fine, answer) = agent.call("retry", again);
    assert!(fine && answer["shares"] == json!({"gpu": 20}), "{answer}");
    for wrong in [json!({"gpu": 0}), json!({"site": 1}), json!(30)] {
        job["shares"] = wrong;
        let (fine, answer) = agent.call("submit", job.clone());
        assert!(!fine && answer["code"] == "bad_value", "{answer}");
    }

    drop(agent.input.take());
    assert!(
        agent.process.wait().unwrap().success(),
        "it ends with the agent"
    );
}

#[test]
fn a_wait_that_nobody_needs_any_more_gets_no_answer() {
    let daemon = Daemon::new("agent-wait");
    let mut agent = Agent::new(&daemon);
    let job = daemon.submit(&[], &["/bin/sleep", &common::odd("30.")]);
    let job: u64 = job.parse().unwrap();
    let wait = json!({"name": "wait", "arguments": {"job": job, "timeout_secs": 600}});
    agent.say(&json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": wait}));
    agent.say(
        &json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}}),
    );
    // `ask` insists on the id, so an answer to number 7 would show.
    let (fine, answer) = agent.call("cancel", json!({"job": job}));
    assert!(fine, "{answer}");
    let (_, answer) = agent.call("wait", json!({"job": job}));
    assert_eq!(answer["state"], "cancelled");
    assert!(
        answer["reason"].as_str().unwrap().contains("me "),
        "{answer}"
    );
    assert_eq!(agent.ask("ping", json!({}))["result"], json!({}));
    drop(agent.input.take());
    agent.process.wait().unwrap();
}

#[test]
fn a_wait_of_an_agent_goes_on_with_the_next_scheduler() {
    let mut daemon = Daemon::new("agent-next");
    let mut agent = Agent::new(&daemon);
    let job = daemon.submit(&[], &["/bin/sleep", "3"]);
    let job: u64 = job.parse().unwrap();
    let wait = json!({"name": "wait", "arguments": {"job": job}});
    agent.say(&json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": wait}));
    thread::sleep(Duration::from_secs(1));
    daemon.crash();
    daemon.start();
    let mut line = String::new();
    agent.output.read_line(&mut line).unwrap();
    let answer: Value = serde_json::from_str(&line).unwrap();
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    let job: Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        (&answer["id"], &job["state"]),
        (&json!(7), &json!("succeeded"))
    );
    agent.end();
}

impl Agent {
    /// Everything that is said up to the answer to a last question.
    fn heard(&mut self) -> Vec<Value> {
        self.say(&json!({"jsonrpc": "2.0", "id": "last", "method": "ping"}));
        let mut all = Vec::new();
        loop {
            let mut line = String::new();
            self.output.read_line(&mut line).unwrap();
            let answer: Value = serde_json::from_str(&line).unwrap();
            if answer["id"] == "last" {
                return all;
            }
            all.push(answer);
        }
    }

    fn end(mut self) {
        drop(self.input.take());
        self.process.wait().unwrap();
    }
}

fn small(daemon: &Daemon, script: &str) -> Value {
    json!({"command": ["/bin/sh", "-c", script], "cwd": daemon.folder,
        "need_gb": 0.01, "can_stop": true, "uses_gpu": false})
}

/// The version that this session has agreed on has them, and whoever speaks it
/// must take them.
#[test]
fn several_requests_in_one_message_are_all_answered() {
    let daemon = Daemon::new("agent-batch");
    let mut agent = Agent::new(&daemon);
    agent.say(&json!([
        {"jsonrpc": "2.0", "id": 1, "method": "ping"},
        {"jsonrpc": "2.0", "id": 2, "method": "ping"},
    ]));
    let heard = agent.heard();
    agent.end();
    let ids: Vec<_> = heard.iter().map(|answer| &answer["id"]).collect();
    assert_eq!(ids, [&json!(1), &json!(2)]);
}

#[test]
fn a_job_is_not_accepted_without_a_word_if_the_call_is_cancelled() {
    let daemon = Daemon::new("agent-esc");
    let mut agent = Agent::new(&daemon);
    let call = json!({"name": "submit", "arguments": small(&daemon, "sleep 1")});
    let call = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call});
    let never_mind =
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}});
    let both = format!("{call}\n{never_mind}\n");
    let input = agent.input.as_mut().unwrap();
    input.write_all(both.as_bytes()).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3));
    let heard = agent.heard();
    agent.end();
    let (_, list) = daemon.ask(&["list"]);
    let accepted = list["totals"] != json!({});
    assert!(
        !accepted || !heard.is_empty(),
        "there is a job, and whoever has submitted it does not know: {list}"
    );
}

/// It is refused, but whoever waits for something else still gets that.
#[test]
fn a_message_that_is_too_long_does_not_end_everything_else() {
    let daemon = Daemon::new("agent-long");
    let mut agent = Agent::new(&daemon);
    let job = daemon.submit(&[], &["/bin/sleep", "2"]);
    let job: u64 = job.parse().unwrap();
    let wait = json!({"name": "wait", "arguments": {"job": job, "timeout_secs": 20}});
    agent.say(&json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": wait}));
    let mut long = small(&daemon, "true");
    long["env"] = json!({"DATA": "x".repeat(2_100_000)});
    let long = json!({"name": "submit", "arguments": long});
    let long = json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": long});
    let _ = writeln!(agent.input.as_mut().unwrap(), "{long}");
    let mut heard = Vec::new();
    let mut line = String::new();
    while agent.output.read_line(&mut line).unwrap() > 0 {
        let answer: Value = serde_json::from_str(&line).unwrap();
        line.clear();
        heard.push(answer);
        if heard.last().unwrap()["id"] == 7 {
            break;
        }
    }
    let about = |id| heard.iter().find(|a| a["id"] == id);
    assert!(about(8).unwrap()["error"].is_object(), "{heard:?}");
    let (is_job, end) = (about(7).unwrap(), "succeeded");
    assert!(is_job.to_string().contains(end), "{heard:?}");
    // The rest of a line without an end is not taken for another message.
    let input = agent.input.as_mut().unwrap();
    let much = "[1,".repeat(1 << 20);
    for _ in 0..23 {
        input.write_all(much.as_bytes()).unwrap();
    }
    input.write_all(b"\n").unwrap();
    let heard = agent.heard();
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert_eq!(heard[0]["error"]["code"], -32600);
    agent.end();
}

/// An agent that comes back tomorrow may well choose the same words again.
#[test]
fn whoever_uses_an_old_request_id_hears_that_nothing_was_started() {
    let daemon = Daemon::new("agent-old");
    let mut job = small(&daemon, "echo once >> ran; cat input");
    job["request_id"] = json!("check-the-input");
    std::fs::write(daemon.folder.join("input"), "good\n").unwrap();
    let mut agent = Agent::new(&daemon);
    let (_, first) = agent.call("submit", job.clone());
    agent.call("wait", json!({"job": first["job"]}));
    agent.end();

    std::fs::write(daemon.folder.join("input"), "bad\n").unwrap();
    let mut other = Agent::new(&daemon);
    let (fine, answer) = other.call("submit", job);
    other.end();
    let ran = std::fs::read_to_string(daemon.folder.join("ran")).unwrap();
    assert_eq!(ran, "once\n");
    assert!(fine && answer["state"] == "succeeded", "{answer}");
    let note = answer["notes"][0].as_str().unwrap_or_default();
    assert!(note.contains("belongs to job 1"), "{answer}");
}

#[test]
fn a_run_that_cannot_exist_is_refused_both_ways() {
    let daemon = Daemon::new("agent-zero");
    let job = daemon.submit(&[], &["/bin/echo", "hello"]);
    daemon.ask(&["wait", &job]);
    let (code, _) = daemon.ask(&["logs", &job, "0"]);
    assert_eq!(code, 2);
    let mut agent = Agent::new(&daemon);
    let (fine, answer) = agent.call("logs", json!({"job": 1, "attempt": 0}));
    agent.end();
    assert!(!fine, "{answer}");
}

/// The scheduler deletes logs when they take too much room.
#[test]
fn a_log_that_was_deleted_does_not_look_like_a_silent_job() {
    let daemon = Daemon::new("agent-log");
    let job = daemon.submit(&[], &["/bin/sh", "-c", "echo what went wrong; exit 1"]);
    daemon.ask(&["wait", &job]);
    std::fs::remove_file(daemon.file(&job, "attempt-1.log")).unwrap();
    let mut agent = Agent::new(&daemon);
    let (fine, answer) = agent.call("logs", json!({"job": 1}));
    agent.end();
    assert!(!fine || !answer["notes"].is_null(), "{answer}");
}

/// Some start the program with a handful of variables and none of the others.
#[test]
fn a_job_cannot_wait_for_itself_through_an_agent_that_passes_on_little() {
    let daemon = Daemon::new("agent-inside");
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x"}}});
    let wait = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "wait", "arguments": {"job": 1, "timeout_secs": 1}}});
    let script = format!(
        "(echo '{hello}'; echo '{wait}'; sleep 4) | \
         env -i HOME=\"$HOME\" PATH=\"$PATH\" SMARTQUEUE_HOME='{}' '{}' mcp",
        daemon.folder.join("home").display(),
        env!("CARGO_BIN_EXE_smartqueue"),
    );
    let job = daemon.submit(&[], &["/bin/sh", "-c", &script]);
    daemon.ask(&["wait", &job]);
    let said = daemon.read(&job, "attempt-1.log");
    let last = said.lines().last().unwrap_or_default();
    assert!(last.contains("nested_wait"), "{last}");
}

/// The same as above, but the folder of the job has been deleted since.
#[test]
fn an_old_request_id_is_named_even_if_its_folder_is_gone() {
    let daemon = Daemon::new("agent-gone");
    let work = daemon.folder.join("work");
    std::fs::create_dir(&work).unwrap();
    let mut job = small(&daemon, "true");
    job["cwd"] = json!(work);
    job["request_id"] = json!("check-the-input");
    let mut agent = Agent::new(&daemon);
    let (_, first) = agent.call("submit", job.clone());
    agent.call("wait", json!({"job": first["job"]}));
    std::fs::remove_dir(&work).unwrap();
    let (fine, answer) = agent.call("submit", job);
    agent.end();
    assert!(
        !fine || answer["notes"].to_string().contains("belongs to job"),
        "it looks as if the new work had succeeded: {answer}"
    );
}

/// Whoever waits for number 1 or 2 has to hear about it.
#[test]
fn everybody_in_a_message_that_is_too_long_gets_an_answer() {
    let daemon = Daemon::new("agent-many");
    let mut agent = Agent::new(&daemon);
    agent.say(&json!([
        {"jsonrpc": "2.0", "id": 1, "method": "ping"},
        {"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {"data": "x".repeat(2_100_000)}},
    ]));
    let heard = agent.heard();
    agent.end();
    let ids: Vec<_> = heard.iter().map(|answer| &answer["id"]).collect();
    assert_eq!(ids, [&json!(1), &json!(2)], "{heard:?}");
}
