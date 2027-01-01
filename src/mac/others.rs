//! Who else is using the memory, for whoever wonders why a job is waiting.
//! Only names and sizes. A command line may hold secrets, so it is never read.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::io;
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use super::helper::Helper;
use super::proc;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Outside {
    pub name: String,
    pub mb: u64,
}

/// The `n` programs that use the most memory, the biggest one first. `ours`
/// holds the unique ids of all processes that are not to be counted; this
/// program itself is only left out if it is among them.
///
/// Whatever belongs to the same app counts as one program, and so does
/// whatever has the same name. The kernel is not a program and is left out.
///
/// macOS does not let us read the processes of other users, such as
/// `WindowServer`. `top` may, so it is asked about those. That takes a third
/// of a second, and up to two seconds for a process that runs in the
/// background. So this is only for when somebody wants to know, and not for a
/// thread that others wait for. If `top` does not answer in time, those
/// processes are missing.
pub fn biggest_outside(ours: &HashSet<u64>, n: usize) -> io::Result<Vec<Outside>> {
    let mut found = Vec::new();
    let mut unread = HashSet::new();
    for proc in proc::all()? {
        let pid = proc.ident.pid;
        if ours.contains(&proc.ident.unique) {
            continue;
        }
        match proc::footprint(pid) {
            Some(bytes) => found.push((app_name(pid), bytes)),
            None => {
                unread.insert(pid);
            }
        }
    }
    // The rest is still worth knowing without it.
    if let Ok(list) = ask_top() {
        found.extend(pick(&list, &unread));
    }
    Ok(add_up(found, n))
}

fn app_name(pid: i32) -> String {
    let app = responsible(pid).map(proc::name);
    app.filter(|name| !name.is_empty())
        .unwrap_or_else(|| proc::name(pid))
}

/// The process that macOS holds responsible for this one: the app that it is
/// a helper of or that has started it, or the process itself.
fn responsible(pid: i32) -> Option<i32> {
    type Ask = extern "C" fn(i32) -> i32;
    // Apple does not publish this function, so a later macOS may not have it.
    // If it were linked, the whole program would not start there.
    static ASK: LazyLock<Option<Ask>> = LazyLock::new(|| {
        let name = c"responsibility_get_pid_responsible_for_pid";
        // SAFETY: a valid name. If there is such a function, it takes a
        // process number and returns one, or -1.
        unsafe {
            let address = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
            (!address.is_null()).then(|| std::mem::transmute::<*mut c_void, Ask>(address))
        }
    });
    ASK.map(|ask| ask(pid)).filter(|&app| app > 0)
}

/// One line for each process. It shows only the first 16 letters of a name.
fn ask_top() -> io::Result<String> {
    static TOP: Helper = Helper::new();
    // Whoever asks us gives up after 5 seconds without a sign of life.
    const PATIENCE: Duration = Duration::from_secs(4);
    let mut top = Command::new("/usr/bin/top");
    top.args(["-l", "1", "-stats", "pid,mem,command"]);
    Ok(TOP.ask(top, PATIENCE)?.text)
}

/// Take what `top` says about these processes. Any other one was read already,
/// or is ours, or has started since and may be ours.
fn pick(list: &str, wanted: &HashSet<i32>) -> Vec<(String, u64)> {
    let line = |line: &str| {
        let (pid, rest) = line.trim_start().split_once(' ')?;
        let (size, name) = rest.trim_start().split_once(' ')?;
        if !wanted.contains(&pid.parse().ok()?) {
            return None;
        }
        Some((name.trim().to_owned(), bytes(size)?))
    };
    list.lines().filter_map(line).collect()
}

/// `top` writes sizes as `9248K` or `214M`.
fn bytes(size: &str) -> Option<u64> {
    let (number, unit) = size.split_at(size.find(|c: char| !c.is_ascii_digit())?);
    let unit = match unit {
        "B" => 1,
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        "T" => 1 << 40,
        _ => return None,
    };
    number.parse::<u64>().ok()?.checked_mul(unit)
}

fn add_up(found: Vec<(String, u64)>, n: usize) -> Vec<Outside> {
    let mut sums: HashMap<String, u64> = HashMap::new();
    for (name, bytes) in found {
        // It has ended while we were looking.
        if !name.is_empty() {
            *sums.entry(name).or_default() += bytes;
        }
    }
    let mut sums: Vec<_> = sums.into_iter().collect();
    sums.sort_by(|(a, x), (b, y)| y.cmp(x).then_with(|| a.cmp(b)));
    sums.truncate(n);
    sums.into_iter()
        .map(|(name, bytes)| Outside {
            name,
            mb: bytes >> 20,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_top_is_understood() {
        let list = "\
Processes: 3 total, 1 running, 2 sleeping, 9 threads
2030/01/02 03:04:05
PhysMem: 12G used (2G wired, 0B compressor), 4G unused.

PID    MEM   COMMAND
812    9248K counter
77     214M  Notes Helper (R
76     3G    Notes Helper (R
5      1G    already read
4      N/A   gone
0      39M   kernel_task
";
        let wanted = [812, 77, 76, 4].into();
        let helper = || "Notes Helper (R".to_owned();
        assert_eq!(
            pick(list, &wanted),
            [
                ("counter".to_owned(), 9248 << 10),
                (helper(), 214 << 20),
                (helper(), 3 << 30),
            ]
        );
    }

    #[test]
    fn the_same_name_counts_as_one_program() {
        let found = [
            ("editor", 300),
            ("browser", 200),
            ("", 900),
            ("browser", 250),
            ("clock", 1),
        ];
        let found = found.map(|(name, mb)| (name.to_owned(), mb << 20));
        let outside = |name: &str, mb| Outside {
            name: name.to_owned(),
            mb,
        };
        assert_eq!(
            add_up(found.to_vec(), 2),
            [outside("browser", 450), outside("editor", 300)]
        );
    }

    /// `launchd` belongs to root, so only `top` can tell about it.
    #[test]
    fn processes_of_others_are_listed_and_ours_are_not() {
        let has_launchd = |ours: &HashSet<u64>| {
            let list = biggest_outside(ours, usize::MAX).unwrap();
            assert!(list.is_sorted_by_key(|o| std::cmp::Reverse(o.mb)));
            list.iter().any(|o| o.name == "launchd")
        };
        // On a busy machine `top` may need longer than it is given. Then these
        // processes are missing, as intended, and until it has ended it is not
        // started again.
        let begun = std::time::Instant::now();
        while !has_launchd(&HashSet::new()) {
            println!("after {:?}: {:?}", begun.elapsed(), ask_top().err());
            assert!(begun.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(500));
        }
        let everybody = proc::all().unwrap();
        let everybody = everybody.iter().map(|p| p.ident.unique).collect();
        assert!(!has_launchd(&everybody));
    }

    #[test]
    fn a_child_belongs_to_the_same_app_as_we_do() {
        let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let own = responsible(std::process::id() as i32);
        let of_child = responsible(child.id() as i32);
        crate::testing::end(&mut child);
        assert!(own.is_some());
        assert_eq!(own, of_child);
    }
}
