//! Asking another program something, without depending on it.

use std::io::{self, Read};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// Far more than any answer. After that the pipe is closed, so a program that
/// writes without end cannot fill our memory.
const LONGEST_ANSWER: u64 = 1 << 20;

pub struct Answer {
    pub status: ExitStatus,
    pub text: String,
}

/// One kind of question that a program answers for us now and then.
///
/// We do not signal a program that hangs, we only stop waiting for it. Until
/// it has ended it is not started again. Otherwise there would be one more of
/// them with every question.
pub struct Helper {
    busy: AtomicBool,
}

impl Helper {
    pub const fn new() -> Self {
        Helper {
            busy: AtomicBool::new(false),
        }
    }

    /// Run the command with an empty environment and wait for its answer, but
    /// no longer than `patience`.
    pub fn ask(&'static self, command: Command, patience: Duration) -> io::Result<Answer> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the program that was asked last time has not ended yet",
            ));
        }
        let (tell, answer) = mpsc::channel();
        // The thread stays with the program to the end, so no zombie is left.
        let waiter = thread::Builder::new().name("helper".into()).spawn(move || {
            let done = run(command);
            self.busy.store(false, Ordering::SeqCst);
            let _ = tell.send(done);
        });
        if let Err(error) = waiter {
            self.busy.store(false, Ordering::SeqCst);
            return Err(error);
        }
        answer.recv_timeout(patience).unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("no answer within {} seconds", patience.as_secs_f32()),
            ))
        })
    }
}

fn run(mut command: Command) -> io::Result<Answer> {
    let mut child = command
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut data = Vec::new();
    let read = match child.stdout.take() {
        Some(output) => output.take(LONGEST_ANSWER).read_to_end(&mut data),
        None => Ok(0),
    };
    // First collect the child, whatever became of its answer.
    let status = child.wait()?;
    read?;
    Ok(Answer {
        status,
        text: String::from_utf8_lossy(&data).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const LONG: Duration = Duration::from_secs(20);

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn brings_back_the_answer_and_how_it_ended() {
        static HELPER: Helper = Helper::new();
        let answer = HELPER.ask(shell("echo 42; exit 3"), LONG).unwrap();
        assert_eq!(answer.text, "42\n");
        assert_eq!(answer.status.code(), Some(3));
        let missing = HELPER.ask(Command::new("/no/such/program"), LONG);
        assert_eq!(missing.err().unwrap().kind(), io::ErrorKind::NotFound);
        assert!(HELPER.ask(shell("true"), LONG).is_ok(), "it is free again");
    }

    #[test]
    fn a_program_that_hangs_is_not_waited_for_and_not_started_twice() {
        static HELPER: Helper = Helper::new();
        let asked = Instant::now();
        let mut sleep = Command::new("/bin/sleep");
        sleep.arg("2");
        let kind = |answer: io::Result<Answer>| answer.err().map(|e| e.kind());
        let first = HELPER.ask(sleep, Duration::from_millis(50));
        let second = HELPER.ask(shell("true"), LONG);
        assert!(asked.elapsed() < Duration::from_secs(2));
        assert_eq!(kind(first), Some(io::ErrorKind::TimedOut));
        assert_eq!(kind(second), Some(io::ErrorKind::WouldBlock));
        while kind(HELPER.ask(shell("true"), LONG)).is_some() {
            assert!(asked.elapsed() < LONG, "never free again");
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn a_program_that_never_stops_writing_is_cut_off() {
        static HELPER: Helper = Helper::new();
        let answer = HELPER.ask(Command::new("/usr/bin/yes"), LONG).unwrap();
        assert_eq!(answer.text.len() as u64, LONGEST_ANSWER);
        assert!(!answer.status.success());
    }
}
