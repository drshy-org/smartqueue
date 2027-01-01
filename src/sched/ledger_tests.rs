//! The ledger is slow, or takes something although nobody waited for it.

use super::*;

/// The drive is busy for three seconds, and only when the job is about to
/// start. Everything is stored in the end.
#[test]
fn a_busy_drive_is_not_the_fault_of_the_job() {
    let mut life = quiet();
    life.submit(job("a", 1_000));
    let mut slow = 0;
    for _ in 0..600 {
        let settled = life.ask(|s| s.trouble().is_none()) && life.alarms().is_empty();
        let waits = life.world(|w| {
            let entry = &w.ledger[&1];
            let active = entry.attempt.as_ref().is_some_and(Attempt::is_active);
            entry.job.state.is_waiting() && !active && w.late_until.is_none()
        });
        // Three times. After that it is as fast as ever.
        let busy = settled && waits && slow < 3;
        life.world(|w| w.slow_save_ms = if busy { 3_000 } else { 0 });
        life.ask(Scheduler::tick);
        let late = life.world(|w| w.late_until.is_some());
        slow += u32::from(busy && late);
        life.world(|w| {
            w.now += 500;
            w.step_everyone();
        });
    }
    assert_eq!(slow, 3);
    let entry = life.view(1).entry;
    let tried = life.world(|w| w.runs.len());
    assert_eq!(
        life.states(),
        [Running],
        "supervisors that were ever started: {tried}, {} failed starts: {}",
        entry.job.start_failures,
        entry.job.reason
    );
}

/// The machine is shut down. The last thing that was written took too long, but
/// by now the drive has all the time in the world.
#[test]
fn a_proper_end_is_written_down_even_if_the_ledger_was_late_before() {
    let mut life = quiet();
    life.submit(NewJob {
        uses_gpu: true,
        ..job("a", 1_000)
    });
    life.pass(5);
    assert_eq!(life.states(), [Running]);
    life.submit(job("b", 1_000));
    life.world(|w| w.slow_save_ms = 3_000);
    life.ask(Scheduler::tick);
    assert!(life.world(|w| w.late_until.is_some()));
    life.world(|w| {
        w.slow_save_ms = 0;
        w.now += 10_000;
    });
    let ended = life.ask(Scheduler::shut_down);
    life.sched = None;
    life.world(World::reboot);
    life.pass(5);
    let entry = life.view(1).entry;
    let slots = life.ask(Scheduler::machine).gpu;
    assert!(
        entry.job.state != Interrupted && slots.slots > 1,
        "the end: {ended:?}, the job: {}, GPU jobs: {} because {}",
        entry.job.reason,
        slots.slots,
        slots.why
    );
}
