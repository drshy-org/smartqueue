//! Memory that several processes of a job have in common.
//!
//! After a fork, parent and child share all pages until one of them writes,
//! and some programs share memory on purpose. macOS charges a page to every
//! process that has touched it. So four workers that read the same 10 GB seem
//! to use 40 GB, and would be stopped for a limit that they are far below.

use std::collections::HashMap;

/// `struct proc_regioninfo`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Region {
    protection: u32,
    max_protection: u32,
    inheritance: u32,
    flags: u32,
    offset: u64,
    behavior: u32,
    user_wired_count: u32,
    user_tag: u32,
    pages_resident: u32,
    pages_shared_now_private: u32,
    pages_swapped_out: u32,
    pages_dirtied: u32,
    ref_count: u32,
    shadow_depth: u32,
    share_mode: u32,
    private_pages_resident: u32,
    shared_pages_resident: u32,
    obj_id: u32,
    depth: u32,
    address: u64,
    size: u64,
}
const PROC_PIDREGIONINFO: i32 = 7;

/// What a process has, in pages: its own, and for each piece of memory how much
/// of it may be shared with somebody.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Pages {
    own: u64,
    shared: Vec<(u32, u64)>,
}

fn read(pid: i32) -> Pages {
    let mut pages = Pages::default();
    let mut shared: HashMap<u32, u64> = HashMap::new();
    let mut address = 0;
    loop {
        let mut region = Region::default();
        let size = size_of::<Region>() as i32;
        // SAFETY: the kernel writes at most the given number of bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                PROC_PIDREGIONINFO,
                address,
                (&raw mut region).cast(),
                size,
            )
        };
        let next = region.address.saturating_add(region.size);
        if got < size || next <= address {
            break;
        }
        address = next;
        // Pages that only mirror a file do not count as used.
        let used = u64::from(region.pages_dirtied) + u64::from(region.pages_swapped_out);
        let own = if region.ref_count > 1 {
            u64::from(region.pages_shared_now_private).min(used)
        } else {
            used
        };
        pages.own += own;
        if used > own {
            *shared.entry(region.obj_id).or_default() += used - own;
        }
    }
    pages.shared = shared.into_iter().collect();
    pages.shared.sort_unstable();
    pages
}

/// How much of the sum is there only once, although several are charged for it.
/// `charged` has the oldest process first, with the bytes that it is charged.
pub fn counted_twice(charged: &[(i32, u64)]) -> u64 {
    if charged.len() < 2 {
        return 0;
    }
    // SAFETY: no pointers.
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(16_384);
    let all: Vec<_> = charged
        .iter()
        .map(|&(pid, bytes)| (bytes / page, read(pid)))
        .collect();
    repeated(&all) * page
}

/// Whoever has not touched the shared pages is not charged for them, and there
/// is no telling directly. But it cannot be more than what it is charged beyond
/// its own.
fn repeated(all: &[(u64, Pages)]) -> u64 {
    let mut counted: HashMap<u32, u64> = HashMap::new();
    let mut twice = 0;
    for (charged, pages) in all {
        let mut room = charged.saturating_sub(pages.own);
        for (piece, amount) in &pages.shared {
            let known = counted.get(piece).copied().unwrap_or(0);
            let again = known.min(*amount).min(room);
            twice += again;
            room -= again;
        }
        for (piece, amount) in &pages.shared {
            let known = counted.entry(*piece).or_default();
            let new = amount.saturating_sub(*known).min(room);
            *known += new;
            room -= new;
        }
    }
    twice
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(charged: u64, own: u64, shared: &[(u32, u64)]) -> (u64, Pages) {
        let shared = shared.to_vec();
        (charged, Pages { own, shared })
    }

    #[test]
    fn what_all_have_in_common_counts_once() {
        let parent = process(1_050, 50, &[(1, 1_000)]);
        let reader = process(1_010, 10, &[(1, 1_000)]);
        assert_eq!(repeated(std::slice::from_ref(&parent)), 0);
        let all = [parent.clone(), reader.clone(), reader.clone()];
        assert_eq!(repeated(&all), 2_000);
        // The parent may be gone.
        assert_eq!(repeated(&[reader.clone(), reader]), 1_000);
        // One has changed most of it, so that part is its own.
        let writer = process(1_010, 710, &[(1, 300)]);
        assert_eq!(repeated(&[parent, writer]), 300);
    }

    #[test]
    fn whoever_has_not_touched_it_is_not_charged_for_it() {
        let parent = process(1_050, 50, &[(1, 1_000)]);
        let idle = process(12, 10, &[(1, 1_000)]);
        assert_eq!(repeated(&[parent.clone(), idle.clone()]), 2);
        // Then it does not count for the next one either.
        assert_eq!(repeated(&[idle, parent.clone(), parent]), 2 + 1_000);
    }

    #[test]
    fn strangers_have_nothing_in_common() {
        let one = process(1_050, 50, &[(1, 1_000)]);
        let other = process(1_050, 50, &[(2, 1_000)]);
        assert_eq!(repeated(&[one, other]), 0);
    }
}
