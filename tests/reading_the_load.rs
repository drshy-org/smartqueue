//! Whoever reads how busy the machine is does it every second, for days. This
//! has a process of its own, because the other tests use memory as well.

use std::cell::Cell;

use smartqueue::core::load::LoadReader;
use smartqueue::mac::load::MacLoad;
use smartqueue::mac::proc;

/// More than half an hour of readings.
const ROUNDS: u32 = 2_000;

unsafe extern "C" {
    fn mach_port_names(
        task: libc::mach_port_t,
        names: *mut *mut u32,
        many: *mut u32,
        kinds: *mut *mut u32,
        many_kinds: *mut u32,
    ) -> i32;
    fn mach_port_get_refs(task: libc::mach_port_t, name: u32, right: u32, refs: *mut u32) -> i32;
}

/// How often this process holds something that belongs to macOS.
fn held() -> u32 {
    const SEND: u32 = 0;
    // SAFETY: valid places for the answers. The two lists are given back.
    unsafe {
        #[allow(deprecated)]
        let task = libc::mach_task_self();
        let (mut names, mut kinds) = (std::ptr::null_mut(), std::ptr::null_mut());
        let (mut many, mut many_kinds) = (0, 0);
        let rc = mach_port_names(
            task,
            &raw mut names,
            &raw mut many,
            &raw mut kinds,
            &raw mut many_kinds,
        );
        assert_eq!(rc, 0);
        let mut sum = 0;
        for i in 0..many as usize {
            let mut refs = 0;
            // One that is no right to send has none.
            if mach_port_get_refs(task, *names.add(i), SEND, &raw mut refs) == 0 {
                sum += refs;
            }
        }
        for (list, many) in [(names, many), (kinds, many_kinds)] {
            libc::vm_deallocate(task, list as usize, many as usize * size_of::<u32>());
        }
        sum
    }
}

#[test]
fn reading_for_a_long_time_keeps_nothing() {
    let reader = MacLoad::new().unwrap();
    // Sometimes programs come and go so fast that it gives up.
    let unknown = Cell::new(0);
    let round = || {
        unknown.set(unknown.get() + u32::from(reader.gpu_times().is_none()));
        assert!(reader.processors().is_some());
        assert!(reader.gpu_percent().is_some());
    };
    let used_kb = || proc::footprint(std::process::id() as i32).unwrap() / 1024;
    (0..200).for_each(|_| round());
    let before = (used_kb(), held());
    (0..ROUNDS).for_each(|_| round());
    let after = (used_kb(), held());
    println!("{before:?} -> {after:?}, {unknown:?} unknown");
    assert!(unknown.get() < ROUNDS / 10, "{unknown:?}");
    assert!(after.0 < before.0 + 2_048, "KB: {before:?} -> {after:?}");
    assert!(after.1 < before.1 + 20, "handles: {before:?} -> {after:?}");
}
