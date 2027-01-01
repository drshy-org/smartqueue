//! Lets the experiments signal a process they have started, through the same
//! checks as everything else. Exit code 0: sent, 3: not sent.

use std::path::PathBuf;

use smartqueue::mac::signal::{Ours, Outcome, send};
use smartqueue::ports::Ident;

const USAGE: &str = "signal-ours LIST LOG WHY PID UNIQUE SIGNAL";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [list, log, why, pid, unique, signal] = args.as_slice() else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let ours = std::fs::read(list)
        .ok()
        .and_then(|data| serde_json::from_slice::<Ours>(&data).ok());
    let (Some(ours), Ok(pid), Ok(unique), Ok(signal)) =
        (ours, pid.parse(), unique.parse(), signal.parse())
    else {
        eprintln!("unusable list or number\n{USAGE}");
        std::process::exit(2);
    };
    match send(
        &ours,
        &Ident { pid, unique },
        signal,
        why,
        &PathBuf::from(log),
    ) {
        Outcome::Sent => {}
        Outcome::Gone => {
            println!("it has ended already");
            std::process::exit(3);
        }
        Outcome::Refused(why) => {
            println!("{why}");
            std::process::exit(3);
        }
    }
}
