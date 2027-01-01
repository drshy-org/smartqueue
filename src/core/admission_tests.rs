use super::super::model::Level;
use super::super::order::Rule;
use super::*;

fn shares(of: &[(&str, u32)]) -> Shares {
    of.iter().map(|&(name, n)| (name.to_owned(), n)).collect()
}

/// 47 GB in all, of which jobs can have 40.
fn rules() -> Rules {
    Rules {
        reserve_mb: 7_000,
        shares: shares(&[("gpu", 100), ("license", 2), ("site", 10)]),
        ..Rules::for_machine(47_000, 1_000_000)
    }
}

const TWO: Gpu = Gpu {
    slots: 2,
    limit_mb: Some(38_400),
    closed: false,
    unknown: false,
    left_behind_mb: 0,
    left_behind: Vec::new(),
};

const LONG: u64 = 900_000;

fn waits(id: JobId, need_mb: u64) -> Waiting {
    Waiting {
        facts: Facts {
            id,
            level: Level::Normal,
            folder: "/".into(),
            submitter: format!("{id}"),
            need_mb,
            least_mb: need_mb,
            uses_gpu: false,
            shares: Shares::new(),
            can_stop: true,
            waited_ms: 0,
            line_no: id,
            place: Some(id),
            passed_over: 0,
            memory_stops: 0,
            held: false,
        },
        hold: None,
        mem_kept_ms: None,
        shares_kept_ms: None,
        outside_ms: 0,
    }
}

fn long(mut w: Waiting) -> Waiting {
    w.facts.waited_ms = LONG;
    w
}

fn on_gpu(w: Waiting) -> Waiting {
    let mut w = with(w, &[("gpu", 50)]);
    w.facts.uses_gpu = true;
    w
}

fn with(mut w: Waiting, more: &[(&str, u32)]) -> Waiting {
    w.facts.shares.extend(shares(more));
    w
}

/// It is running now.
fn started(w: &Waiting, now: u64) -> Active {
    Active {
        uses_gpu: w.facts.uses_gpu,
        shares: w.facts.shares.clone(),
        started_ms: now,
        ..runs(w.facts.id, w.facts.need_mb)
    }
}

/// It uses all that it has asked for.
fn runs(id: JobId, mb: u64) -> Active {
    Active {
        id,
        uses_gpu: false,
        shares: Shares::new(),
        held_mb: mb,
        used_mb: mb,
        started_ms: 10,
        stuck: false,
    }
}

fn gpu_runs(id: JobId, mb: u64) -> Active {
    Active {
        uses_gpu: true,
        shares: shares(&[("gpu", 50)]),
        ..runs(id, mb)
    }
}

const NOW: u64 = 1_000_000;

/// Nothing else is on this machine.
fn planned(waiting: &[Waiting], active: &[Active], gpu: &Gpu) -> Plan {
    let used: u64 = active.iter().map(|a| a.used_mb).sum();
    plan(NOW, 47_000 - used, waiting, active, gpu, &rules())
}

fn waits_of(plan: &Plan, id: JobId) -> Vec<Wait> {
    let entry = plan.line.iter().find(|(job, _)| *job == id);
    entry.expect("it is in line").1.clone()
}

/// The only thing that it waits for.
fn wait_of(plan: &Plan, id: JobId) -> Option<Wait> {
    let mut waits = waits_of(plan, id);
    assert!(waits.len() < 2, "{waits:?}");
    waits.pop()
}

fn after(plan: &Plan, id: JobId) -> Vec<JobId> {
    let after = plan.after.get(&id).into_iter().flatten();
    after.copied().collect()
}

fn shares_for(plan: &Plan) -> Vec<JobId> {
    plan.shares_for.iter().copied().collect()
}

#[test]
fn what_is_promised_is_not_given_away_twice() {
    // It has asked for 30 GB and uses 2 so far.
    let slow = Active {
        used_mb: 2_000,
        ..runs(1, 30_000)
    };
    let p = planned(&[waits(2, 10_001)], std::slice::from_ref(&slow), &TWO);
    assert_eq!(p.start, None);
    let short = Wait::Memory {
        short_mb: 1,
        outside: false,
    };
    assert_eq!(wait_of(&p, 2), Some(short));
    assert_eq!(planned(&[waits(2, 10_000)], &[slow], &TWO).start, Some(2));
    // One that uses more than it asked for does not free anything.
    let greedy = Active {
        held_mb: 1_000,
        ..runs(1, 35_000)
    };
    assert_eq!(planned(&[waits(2, 5_001)], &[greedy], &TWO).start, None);
}

#[test]
fn small_ones_pass_a_big_one_until_it_has_waited_long() {
    let old = runs(1, 20_000);
    let (big, small) = (waits(2, 38_000), waits(3, 10_000));
    let old = &[old];
    let p = planned(&[big.clone(), small.clone()], old, &TWO);
    assert_eq!((p.start, p.passes), (Some(3), vec![2]));
    // The first row: both fit together never, so two GB are free for others.
    for kept in [
        long(big.clone()),
        Waiting {
            facts: Facts {
                passed_over: 5,
                ..big.facts.clone()
            },
            ..big.clone()
        },
    ] {
        let p = planned(&[kept.clone(), small.clone()], old, &TWO);
        assert_eq!((p.start, p.mem_for), (None, Some(2)));
        assert_eq!(after(&p, 2), [1]);
        assert_eq!(wait_of(&p, 3), Some(Wait::KeptFree { for_job: 2 }));
        let p = planned(&[kept, waits(3, 2_000)], old, &TWO);
        assert_eq!(p.start, Some(3));
    }
}

#[test]
fn an_old_job_that_fits_next_to_the_big_one_is_counted() {
    // The example from the rules: 40 GB, one that needs 30, and one of 8 that
    // runs all day. A small one of 2 still fits next to both, then no more.
    let old = runs(1, 8_000);
    let newer = |mb| Active {
        started_ms: NOW,
        ..runs(9, mb)
    };
    let big = Waiting {
        mem_kept_ms: Some(NOW - 5),
        ..long(waits(2, 30_000))
    };
    let p = planned(&[big.clone(), waits(3, 2_000)], &[old, newer(4_000)], &TWO);
    assert_eq!((p.start, p.mem_for), (None, Some(2)));
    assert_eq!(after(&p, 2), [9], "the old one may stay");
    // With 15 GB the old one has to end first. Until then 10 GB are free.
    let active = [runs(1, 15_000), newer(4_000)];
    let one = &[big.clone(), waits(3, 6_000)];
    assert_eq!(planned(one, &active, &TWO).start, Some(3));
    let two = &[big, waits(3, 6_001)];
    assert_eq!(planned(two, &active, &TWO).start, None);
}

#[test]
fn whoever_comes_before_the_big_one_need_not_make_room() {
    let mut urgent = waits(3, 10_000);
    urgent.facts.level = Level::Urgent;
    let p = planned(&[long(waits(2, 38_000)), urgent], &[runs(1, 20_000)], &TWO);
    assert_eq!((p.start, p.mem_for), (Some(3), Some(2)));
}

#[test]
fn nothing_is_kept_free_if_that_would_not_help() {
    let small = waits(3, 1_000);
    // Another program has 30 GB.
    let p = plan(
        NOW,
        17_000,
        &[long(waits(2, 20_000)), small.clone()],
        &[],
        &TWO,
        &rules(),
    );
    assert_eq!((p.start, p.mem_for), (Some(3), None));
    let outside = Wait::Memory {
        short_mb: 10_000,
        outside: true,
    };
    assert_eq!(wait_of(&p, 2), Some(outside));
    // Or one of our own that cannot be stopped.
    let stuck = Active {
        stuck: true,
        ..runs(1, 25_000)
    };
    let p = planned(&[long(waits(2, 20_000)), small.clone()], &[stuck], &TWO);
    assert_eq!((p.start, p.mem_for), (Some(3), None));
    // Or if it could not start anyway.
    for hold in [
        Hold::LeftBehind,
        Hold::Backoff,
        Hold::Calm { left_ms: 1_000 },
    ] {
        let held = Waiting {
            hold: Some(hold),
            ..long(waits(2, 38_000))
        };
        let p = planned(&[held, small.clone()], &[runs(1, 20_000)], &TWO);
        assert_eq!((p.start, p.mem_for), (Some(3), None));
        assert!(p.passes.is_empty(), "it is not memory that it waits for");
        assert_eq!(wait_of(&p, 2), Some(Wait::Hold(hold)));
    }
    // But a start that has come to nothing does not cost it what it has.
    let again = Waiting {
        hold: Some(Hold::Backoff),
        mem_kept_ms: Some(NOW - 1),
        ..long(waits(2, 38_000))
    };
    let p = planned(&[again, waits(3, 3_000)], &[], &TWO);
    assert_eq!((p.start, p.mem_for), (None, Some(2)));
}

#[test]
fn only_one_is_kept_free_for_and_it_is_the_first() {
    let jobs = [
        long(waits(2, 25_000)),
        long(waits(3, 38_000)),
        waits(4, 9_000),
    ];
    let p = planned(&jobs, &[runs(1, 20_000)], &TWO);
    assert_eq!((p.mem_for, p.start), (Some(2), Some(4)));
}

#[test]
fn the_gpu_takes_so_many_and_so_much() {
    let two = [gpu_runs(1, 5_000), gpu_runs(2, 5_000)];
    let p = planned(&[on_gpu(waits(3, 1_000)), waits(4, 1_000)], &two, &TWO);
    assert_eq!(p.start, Some(4));
    assert!(p.passes.is_empty(), "it does not mind");
    let full = Wait::GpuSlots {
        slots: 2,
        by: vec![1, 2],
    };
    let taken = Wait::Share {
        name: "gpu".into(),
        wants: 50,
        taken: 100,
        by: vec![1, 2],
        total: 100,
    };
    assert_eq!(waits_of(&p, 3), [full, taken]);

    let one = [gpu_runs(1, 20_000)];
    let p = planned(&[on_gpu(waits(3, 18_401))], &one, &TWO);
    assert_eq!(wait_of(&p, 3), Some(Wait::GpuMemory { short_mb: 1 }));
    let fits = [on_gpu(waits(3, 18_400))];
    assert_eq!(planned(&fits, &one, &TWO).start, Some(3));
    // Alone it may have more than the limit.
    let alone = [on_gpu(waits(3, 39_000))];
    assert_eq!(planned(&alone, &[runs(1, 500)], &TWO).start, Some(3));

    let unknown = Gpu {
        limit_mb: None,
        ..TWO
    };
    let p = planned(&[on_gpu(waits(3, 1_000))], &[gpu_runs(1, 1_000)], &unknown);
    let only = Wait::GpuSlots {
        slots: 1,
        by: vec![1],
    };
    assert_eq!(wait_of(&p, 3), Some(only));
    let closed = Gpu {
        closed: true,
        ..TWO
    };
    let jobs = [long(on_gpu(waits(3, 1_000))), waits(4, 1_000)];
    let p = planned(&jobs, &[runs(1, 39_500)], &closed);
    assert_eq!((p.mem_for, shares_for(&p)), (None, vec![]));
    assert!(waits_of(&p, 3).contains(&Wait::GpuClosed));
    assert!(wait_of(&p, 4).is_some());
}

#[test]
fn a_big_gpu_job_gets_its_turn() {
    // The one that runs has 20 GB, 34 wait, and small ones of 6 keep coming.
    let old = &[gpu_runs(1, 20_000)];
    let big = on_gpu(waits(2, 34_000));
    let small = on_gpu(waits(3, 6_000));
    let p = planned(&[big.clone(), small.clone()], old, &TWO);
    assert_eq!((p.start, p.passes), (Some(3), vec![2]));
    let p = planned(&[long(big), small, waits(4, 6_000)], old, &TWO);
    assert_eq!(shares_for(&p), [2]);
    assert_eq!(after(&p, 2), [1]);
    assert_eq!(wait_of(&p, 3), Some(Wait::KeptFree { for_job: 2 }));
    // It is short of memory too, but as long as it has no place on the GPU,
    // memory would only lie idle.
    assert_eq!(p.mem_for, None);
    assert_eq!(p.start, Some(4), "without the GPU it goes on");
}

#[test]
fn what_finished_gpu_jobs_left_behind_still_counts() {
    let left = |left_behind_mb| Gpu {
        left_behind_mb,
        ..TWO
    };
    let job = on_gpu(waits(3, 30_000));
    let p = planned(std::slice::from_ref(&job), &[], &left(10_000));
    assert_eq!(wait_of(&p, 3), Some(Wait::GpuMemory { short_mb: 1_600 }));
    assert_eq!(planned(&[job], &[], &left(8_400)).start, Some(3));
    // A small helper does not keep a big job out for ever.
    let big = on_gpu(waits(3, 39_000));
    assert_eq!(
        planned(std::slice::from_ref(&big), &[], &left(1_000)).start,
        Some(3)
    );
    // Nobody knows when it goes, so the small ones need not wait as well.
    let jobs = [long(big), on_gpu(waits(4, 5_000))];
    let p = planned(&jobs, &[], &left(10_000));
    assert_eq!((p.start, shares_for(&p)), (Some(4), vec![]));
}

#[test]
fn what_finished_gpu_jobs_left_behind_keeps_its_share_and_its_place() {
    let left = Gpu {
        left_behind_mb: 10,
        left_behind: vec![(1, 60)],
        ..TWO
    };
    let half = with(waits(3, 1_000), &[("gpu", 41)]);
    let p = planned(&[long(half), on_gpu(waits(4, 1_000))], &[], &left);
    let short = |wants| Wait::Share {
        name: "gpu".into(),
        wants,
        taken: 60,
        by: vec![1],
        total: 100,
    };
    assert_eq!(wait_of(&p, 3), Some(short(41)));
    assert_eq!(wait_of(&p, 4), Some(short(50)));
    // Nobody knows for how long, so nothing is kept free for the first.
    let little = with(waits(5, 1_000), &[("gpu", 40)]);
    let both = [long(with(waits(3, 1_000), &[("gpu", 41)])), little.clone()];
    let p = planned(&both, &[], &left);
    assert_eq!((p.start, shares_for(&p)), (Some(5), vec![]));
    // It is one of the two.
    let running = started(&little, 5);
    let p = planned(&[with(waits(6, 1), &[("gpu", 1)])], &[running], &left);
    let full = Wait::GpuSlots {
        slots: 2,
        by: vec![1, 5],
    };
    assert_eq!(waits_of(&p, 6)[0], full);
}

#[test]
fn shares_are_added_up_by_kind() {
    let license = |id, n| with(waits(id, 1_000), &[("license", n)]);
    let one = started(&license(1, 1), 5);
    let p = planned(&[license(2, 1)], std::slice::from_ref(&one), &TWO);
    assert_eq!(p.start, Some(2));
    let p = planned(
        &[license(2, 2), license(3, 1)],
        std::slice::from_ref(&one),
        &TWO,
    );
    let short = Wait::Share {
        name: "license".into(),
        wants: 2,
        taken: 1,
        by: vec![1],
        total: 2,
    };
    assert_eq!(wait_of(&p, 2), Some(short));
    assert_eq!((p.start, p.passes), (Some(3), vec![2]));
    // Another kind has nothing to do with it.
    let site = with(waits(2, 1_000), &[("site", 10)]);
    assert_eq!(
        planned(&[site], std::slice::from_ref(&one), &TWO).start,
        Some(2)
    );
    // There are fewer now than those that run have taken.
    let mut fewer = rules();
    fewer.shares.insert("license".into(), 1);
    let two = started(&license(1, 2), 5);
    let p = plan(NOW, 40_000, &[license(3, 1)], &[two], &TWO, &fewer);
    assert!(matches!(
        wait_of(&p, 3),
        Some(Wait::Share {
            taken: 2,
            total: 1,
            ..
        })
    ));
}

#[test]
fn whoever_only_has_a_share_of_the_gpu_counts_but_not_with_its_memory() {
    let sharing = |id, mb| with(waits(id, mb), &[("gpu", 10)]);
    let two = [started(&sharing(1, 1_000), 5), gpu_runs(2, 1_000)];
    let p = planned(&[sharing(3, 1_000)], &two, &TWO);
    assert!(matches!(
        wait_of(&p, 3),
        Some(Wait::GpuSlots { slots: 2, .. })
    ));
    // 38 GB of 38.4 are taken by the one that computes.
    let one = [gpu_runs(1, 38_000)];
    assert_eq!(planned(&[sharing(3, 1_500)], &one, &TWO).start, Some(3));
    let one = [started(&sharing(1, 30_000), 5)];
    let p = planned(&[on_gpu(waits(3, 9_000))], &one, &TWO);
    assert_eq!(p.start, Some(3), "nor does the other mind");
    // Stuck, it only keeps what it has. One that computes keeps all others out.
    let stuck = |active: &Active| Active {
        stuck: true,
        ..active.clone()
    };
    let p = planned(&[sharing(3, 1_000)], &[stuck(&one[0])], &TWO);
    assert_eq!(p.start, Some(3));
    let p = planned(&[sharing(3, 1_000)], &[stuck(&gpu_runs(1, 1))], &TWO);
    assert_eq!(wait_of(&p, 3), Some(Wait::GpuClosed));
}

#[test]
fn everything_that_is_missing_is_said() {
    let big = with(on_gpu(waits(3, 39_000)), &[("license", 2)]);
    let one = started(
        &with(on_gpu(waits(1, 9_000)), &[("gpu", 60), ("license", 1)]),
        5,
    );
    let p = planned(std::slice::from_ref(&big), &[one], &TWO);
    let mut names = Vec::new();
    for wait in waits_of(&p, 3) {
        names.push(match wait {
            Wait::Memory { short_mb, .. } => format!("memory {short_mb}"),
            Wait::GpuMemory { short_mb } => format!("gpu memory {short_mb}"),
            Wait::Share { name, taken, .. } => format!("{name} {taken}"),
            other => panic!("{other:?}"),
        });
    }
    assert_eq!(
        names,
        ["memory 8000", "gpu memory 9600", "gpu 60", "license 1"]
    );
    // Together with what is only kept free for somebody else.
    let first = long(with(waits(2, 1_000), &[("license", 2)]));
    let last = with(waits(3, 39_500), &[("license", 1)]);
    let one = started(&with(waits(1, 1_000), &[("license", 1)]), 5);
    let p = planned(&[first, last], &[one], &TWO);
    assert_eq!(shares_for(&p), [2]);
    let short = Wait::Memory {
        short_mb: 500,
        outside: false,
    };
    assert_eq!(waits_of(&p, 3), [short, Wait::KeptFree { for_job: 2 }]);
}

/// It waits for the license. Its share of the GPU is kept as well, although
/// there is enough of that right now, and memory is not.
#[test]
fn all_shares_are_kept_first_and_memory_only_with_them() {
    let big = |id| long(with(on_gpu(waits(id, 30_000)), &[("license", 2)]));
    let licensed = started(&with(waits(1, 1_000), &[("license", 1)]), 5);
    let gpu_too = with(on_gpu(waits(3, 1_000)), &[("gpu", 60)]);
    let p = planned(&[big(2), gpu_too, waits(4, 39_000)], &[licensed], &TWO);
    assert_eq!((shares_for(&p), p.mem_for), (vec![2], None));
    assert_eq!(after(&p, 2), [1]);
    assert_eq!(wait_of(&p, 3), Some(Wait::KeptFree { for_job: 2 }));
    assert_eq!(p.start, Some(4), "the memory would lie idle");
    // Now it has all shares, and somebody else has the memory.
    let on_both = with(on_gpu(waits(3, 10_001)), &[("gpu", 60)]);
    let p = planned(
        &[big(2), on_both, waits(4, 10_001)],
        &[runs(1, 11_000)],
        &TWO,
    );
    assert_eq!((shares_for(&p), p.mem_for), (vec![2], Some(2)));
    assert_eq!(
        waits_of(&p, 3),
        [Wait::KeptFree { for_job: 2 }],
        "said once"
    );
    assert_eq!(wait_of(&p, 4), Some(Wait::KeptFree { for_job: 2 }));
    // What is kept is not taken away by a failed start.
    let again = Waiting {
        hold: Some(Hold::Backoff),
        mem_kept_ms: Some(5),
        shares_kept_ms: Some(5),
        ..big(2)
    };
    let other = with(waits(3, 1_000), &[("license", 1)]);
    let p = planned(&[again, other], &[], &TWO);
    assert_eq!(
        (p.start, shares_for(&p), p.mem_for),
        (None, vec![2], Some(2))
    );
}

#[test]
fn each_kind_is_kept_for_the_first_that_wants_it() {
    let one = [
        started(&with(on_gpu(waits(1, 1_000)), &[("license", 1)]), 5),
        started(&with(waits(9, 1_000), &[("site", 5)]), 5),
    ];
    let first = long(with(on_gpu(waits(2, 1_000)), &[("gpu", 60)]));
    let second = long(with(on_gpu(waits(3, 1_000)), &[("license", 2)]));
    let third = long(with(waits(4, 1_000), &[("site", 10)]));
    let small = with(waits(5, 1_000), &[("license", 1)]);
    let line = [first.clone(), second.clone(), third, small];
    let p = planned(&line, &one, &TWO);
    assert_eq!(shares_for(&p), [2, 3, 4]);
    assert_eq!(wait_of(&p, 5), Some(Wait::KeptFree { for_job: 3 }));
    // Somebody more urgent comes. Now he is the one, but not for the license.
    let mut urgent = first.clone();
    urgent.facts.level = Level::Urgent;
    (urgent.facts.id, urgent.facts.line_no) = (7, 7);
    let p = planned(&[first, second, urgent], &one, &TWO);
    assert_eq!(shares_for(&p), [3, 7]);
}

#[test]
fn nothing_at_all_is_kept_for_whoever_may_not_start_anyway() {
    let one = started(&with(waits(1, 1_000), &[("license", 1)]), 5);
    let small = with(waits(3, 1_000), &[("license", 1)]);
    let both = with(on_gpu(waits(2, 1_000)), &[("license", 2)]);
    let closed = Gpu {
        closed: true,
        ..TWO
    };
    let p = planned(
        &[long(both.clone()), small.clone()],
        std::slice::from_ref(&one),
        &closed,
    );
    assert_eq!((p.start, shares_for(&p)), (Some(3), vec![]));
    // But an answer that comes in a moment is no reason to give anything away.
    let unknown = Gpu {
        unknown: true,
        limit_mb: None,
        left_behind: vec![(9, 1)],
        ..TWO
    };
    let p = planned(
        &[long(both.clone()), small.clone()],
        std::slice::from_ref(&one),
        &unknown,
    );
    assert_eq!((p.start, shares_for(&p)), (None, vec![2]));
    assert!(p.line[0].1.contains(&Wait::GpuUnknown), "{:?}", p.line);
    // The same goes for memory. Whoever has none yet has to wait for that.
    let big = long(on_gpu(waits(2, 35_000)));
    let tiny = waits(3, 10_000);
    for (mem_kept_ms, start) in [(Some(5), None), (None, Some(3))] {
        let big = Waiting {
            mem_kept_ms,
            ..big.clone()
        };
        let p = planned(&[big, tiny.clone()], &[runs(1, 10_000)], &unknown);
        assert_eq!(p.start, start, "{mem_kept_ms:?}");
    }
    // Neither for one that has to wait for the machine to be calm.
    let calm = Waiting {
        hold: Some(Hold::Calm { left_ms: 5 }),
        shares_kept_ms: Some(5),
        mem_kept_ms: Some(5),
        ..long(both.clone())
    };
    let p = planned(&[calm, small.clone()], std::slice::from_ref(&one), &TWO);
    assert_eq!(
        (p.start, shares_for(&p), p.mem_for),
        (Some(3), vec![], None)
    );
    // Nor if one that does not stop has what it needs.
    let stuck = Active { stuck: true, ..one };
    let p = planned(&[long(both), small], &[stuck], &TWO);
    assert_eq!((p.start, shares_for(&p)), (Some(3), vec![]));
}

#[test]
fn only_who_uses_what_a_job_lacks_has_passed_it() {
    let one = [started(&with(waits(1, 1_000), &[("license", 2)]), 5)];
    let first = with(waits(2, 1_000), &[("license", 1), ("site", 1)]);
    for (later, passes) in [
        (waits(3, 1_000), vec![]),
        (on_gpu(waits(3, 1_000)), vec![]),
        (with(waits(3, 1_000), &[("site", 1)]), vec![]),
    ] {
        let p = planned(&[first.clone(), later], &one, &TWO);
        assert_eq!((p.start, p.passes), (Some(3), passes));
    }
    // Everybody uses memory.
    let first = with(waits(2, 39_500), &[("license", 1)]);
    let p = planned(&[first, waits(3, 1_000)], &one, &TWO);
    assert_eq!((p.start, p.passes), (Some(3), vec![2]));
}

/// A generator that needs no other crate and repeats itself exactly.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % sides
    }
}

/// Orders that no sensible person would choose.
fn silly(which: u64) -> Rule {
    match which {
        0 => |j| -j.line_no,
        1 => |j| (j.id * 7_919) % 13,
        2 => |j| i64::try_from(j.need_mb).unwrap(),
        3 => |j| -i64::try_from(j.need_mb).unwrap(),
        4 => |_| i64::MIN,
        _ => |j| i64::try_from(j.waited_ms % 97).unwrap(),
    }
}

/// Whatever the order says, the limits hold. Every plan is carried out and
/// checked against sums made here from nothing but the numbers.
#[test]
fn no_order_gets_around_the_limits() {
    let (mut begun, mut together, mut kept, mut shared) = (0, 0, 0, 0);
    for seed in 0..4_000 {
        let mut dice = Dice(seed);
        let mut r = rules();
        r.order = (0..dice.roll(4))
            .map(|_| ("x", silly(dice.roll(6))))
            .collect();
        let gpu = Gpu {
            slots: 1 + dice.roll(4) as u32,
            limit_mb: (dice.roll(5) > 0).then_some(20_000 + dice.roll(20_000)),
            closed: dice.roll(10) == 0,
            unknown: dice.roll(10) == 0,
            left_behind_mb: dice.roll(3) * dice.roll(3_000),
            left_behind: (0..dice.roll(6) / 4)
                .map(|n| (900 + n as JobId, 1 + dice.roll(50) as u32))
                .collect(),
        };
        let outside = dice.roll(3) * dice.roll(20_000);
        let mut waiting: Vec<_> = (1..=1 + dice.roll(12))
            .map(|id| {
                let mut w = waits(id as JobId, 1 + dice.roll(40_000) / (1 + dice.roll(8)));
                if dice.roll(3) == 0 {
                    w = on_gpu(w);
                }
                for (name, most) in [("gpu", 60), ("license", 2), ("site", 7)] {
                    if dice.roll(4) == 0 {
                        w = with(w, &[(name, 1 + dice.roll(most) as u32)]);
                    }
                }
                w.facts.waited_ms = dice.roll(3) * LONG;
                w.facts.passed_over = dice.roll(8) as u32;
                w.hold = (dice.roll(6) == 0).then_some(Hold::Backoff);
                w.mem_kept_ms = (dice.roll(3) == 0).then(|| dice.roll(2) * 500 + 200);
                w.shares_kept_ms = (dice.roll(3) == 0).then(|| dice.roll(2) * 500 + 200);
                w
            })
            .collect();
        let mut active: Vec<Active> = Vec::new();
        for now in (1_000..).take(30) {
            // Some end, the others grow or take more than they should.
            active.retain(|_| dice.roll(8) > 0);
            for a in &mut active {
                a.used_mb = dice.roll(a.held_mb + a.held_mb / 8 + 1);
                a.held_mb = a.held_mb.max(a.used_mb);
                a.stuck = dice.roll(20) == 0;
            }
            let used: u64 = active.iter().map(|a| a.used_mb).sum();
            let available = 47_000_u64.saturating_sub(outside + used);
            let p = plan(now, available, &waiting, &active, &gpu, &r);
            assert_eq!(p.line.len(), waiting.len());
            kept += usize::from(p.mem_for.is_some());
            let Some(id) = p.start else {
                let all_told = p.line.iter().all(|(_, waits)| !waits.is_empty());
                assert!(all_told, "seed {seed}: one waits and is not told why");
                continue;
            };
            let at = waiting.iter().position(|w| w.facts.id == id).unwrap();
            let job = waiting.remove(at);
            assert!(job.hold.is_none(), "seed {seed}");
            begun += 1;
            let new = Active {
                used_mb: 0,
                ..started(&job, now)
            };
            let others: Vec<_> = active.clone();
            active.push(new.clone());
            // Should all of them take what they have asked for, the reserve
            // is still untouched.
            let to_come: u64 = active
                .iter()
                .map(|a| a.held_mb.saturating_sub(a.used_mb))
                .sum();
            assert!(to_come + r.reserve_mb <= available, "seed {seed}");
            for (name, share) in &new.shares {
                let mut sum = 0;
                for a in &active {
                    sum += a.shares.get(name).copied().unwrap_or(0);
                }
                if name == "gpu" {
                    sum += gpu.left_behind.iter().map(|(_, share)| share).sum::<u32>();
                }
                shared += usize::from(sum > *share);
                assert!(sum <= r.shares[name], "seed {seed}: {name} {sum}");
            }
            if new.shares.contains_key("gpu") {
                assert!(!gpu.closed && !gpu.unknown, "seed {seed}");
                let most = if gpu.limit_mb.is_some() { gpu.slots } else { 1 };
                let with_share = |a: &&Active| a.shares.contains_key("gpu");
                let there = others.iter().filter(with_share).count() + gpu.left_behind.len();
                assert!(there < most as usize, "seed {seed}");
            }
            if new.uses_gpu {
                let others: Vec<_> = others.iter().filter(|a| a.uses_gpu).collect();
                assert!(others.iter().all(|a| !a.stuck), "seed {seed}");
                if !others.is_empty() {
                    together += 1;
                    let sum: u64 = others.iter().map(|a| a.held_mb.max(a.used_mb)).sum();
                    let all = sum + new.held_mb + gpu.left_behind_mb;
                    assert!(all <= gpu.limit_mb.unwrap(), "seed {seed}");
                }
            }
        }
    }
    println!("{begun} {together} {kept} {shared}");
    assert!(begun > 5_000 && together > 300 && kept > 5_000 && shared > 1_000);
}

/// Made-up days on the machine: jobs come and go, every rule that people can
/// choose, and nobody waits for ever.
struct Day {
    rules: Rules,
    gpu: Gpu,
    now: u64,
    waiting: Vec<(Waiting, u64, u64)>,
    active: Vec<(Active, u64)>,
    next: JobId,
    last_place: i64,
}

impl Day {
    fn new(order: &[&str], gpu: Gpu) -> Self {
        let mut rules = rules();
        let named = |n: &&str| {
            *super::super::order::RULES
                .iter()
                .find(|r| r.0 == *n)
                .unwrap()
        };
        rules.order = order.iter().map(named).collect();
        Day {
            rules,
            gpu,
            now: 1_000,
            waiting: Vec::new(),
            active: Vec::new(),
            next: 1,
            last_place: 0,
        }
    }

    fn submit(&mut self, submitter: &str, need_mb: u64, uses_gpu: bool, lasts_secs: u64) -> JobId {
        let job = waits(0, need_mb);
        let job = if uses_gpu { on_gpu(job) } else { job };
        self.submit_with(submitter, job, lasts_secs)
    }

    fn submit_with(&mut self, submitter: &str, mut job: Waiting, lasts_secs: u64) -> JobId {
        let id = self.next;
        self.next += 1;
        (job.facts.id, job.facts.line_no) = (id, id);
        job.facts.submitter = submitter.into();
        job.facts.place = None;
        self.waiting.push((job, self.now, lasts_secs * 1_000));
        id
    }

    fn second(&mut self) -> Vec<JobId> {
        self.second_with(0)
    }

    /// `start_ms`: so long it takes to start a job.
    fn second_with(&mut self, start_ms: u64) -> Vec<JobId> {
        self.now = (self.now / 1_000 + 1) * 1_000;
        let mut now = self.now;
        self.active.retain(|(_, until)| now < *until);
        let mut begun = Vec::new();
        loop {
            let facts: Vec<_> = self.waiting.iter().map(|w| w.0.facts.clone()).collect();
            for (id, place) in super::super::order::seats(&facts, self.last_place) {
                self.last_place = place;
                let job = self.waiting.iter_mut().find(|w| w.0.facts.id == id);
                job.unwrap().0.facts.place = Some(place);
            }
            for (w, since, _) in &mut self.waiting {
                w.facts.waited_ms = now - *since;
            }
            let waiting: Vec<_> = self.waiting.iter().map(|w| w.0.clone()).collect();
            let active: Vec<_> = self.active.iter().map(|a| a.0.clone()).collect();
            let used: u64 = active.iter().map(|a| a.used_mb).sum();
            let p = plan(
                now,
                self.rules.total_mb - used,
                &waiting,
                &active,
                &self.gpu,
                &self.rules,
            );
            for (w, ..) in &mut self.waiting {
                let id = w.facts.id;
                if p.shares_for.contains(&id) {
                    w.shares_kept_ms.get_or_insert(now);
                }
                if p.mem_for == Some(id) {
                    w.mem_kept_ms.get_or_insert(now);
                }
                w.facts.passed_over += u32::from(p.passes.contains(&w.facts.id));
            }
            let Some(id) = p.start else {
                return begun;
            };
            let at = self
                .waiting
                .iter()
                .position(|w| w.0.facts.id == id)
                .unwrap();
            let (job, _, lasts) = self.waiting.remove(at);
            self.active.push((started(&job, now), now + lasts));
            begun.push(id);
            now += start_ms;
        }
    }

    /// Seconds until `id` starts. `each` may submit more every second.
    fn until(&mut self, id: JobId, limit: u64, mut each: impl FnMut(&mut Day, u64)) -> u64 {
        for second in 1..=limit {
            each(self, second);
            if self.second().contains(&id) {
                return second;
            }
        }
        panic!("job {id} has not started within {limit} seconds")
    }
}

const ORDERS: [&[&str]; 5] = [
    &["level", "turns"],
    &["turns", "level"],
    &["level"],
    &["turns"],
    &[],
];

#[test]
fn a_big_job_gets_its_turn_with_every_order() {
    for order in ORDERS {
        // Whether it needs memory or the GPU.
        for (need, uses_gpu) in [(38_000, false), (34_000, true)] {
            let mut day = Day::new(order, TWO);
            for n in 0..4 {
                day.submit(&format!("first {n}"), 9_000, uses_gpu, 300);
            }
            day.second();
            let big = day.submit("big", need, uses_gpu, 60);
            // Every 20 seconds somebody new comes with a small one.
            day.until(big, 7_200, |day, s| {
                if s % 20 == 0 {
                    day.submit(&format!("new {s}"), 9_000, uses_gpu, 200);
                }
            });
        }
    }
}

#[test]
fn a_job_that_runs_all_day_does_not_keep_the_big_one_out() {
    for order in ORDERS {
        let mut day = Day::new(order, TWO);
        day.submit("day", 8_000, false, 80_000);
        day.submit("first", 9_000, false, 300);
        day.second();
        let big = day.submit("big", 30_000, false, 60);
        day.until(big, 7_200, |day, s| {
            if s % 20 == 0 {
                day.submit(&format!("new {s}"), 6_000, false, 200);
            }
        });
    }
}

#[test]
fn on_the_gpu_the_next_one_after_the_present_ones_is_the_big_one() {
    let mut day = Day::new(&["level", "turns"], TWO);
    // Memory is not what they wait for: there is enough for all.
    day.rules.total_mb += 30_000;
    day.submit("a", 20_000, true, 1_500);
    day.second();
    let big = day.submit("b", 34_000, true, 60);
    let mut small = Vec::new();
    let mut others = 0;
    for second in 1..=3_000 {
        if second % 60 == 0 {
            small.push(day.submit("c", 6_000, true, 50));
            day.submit("d", 1_000, false, 10);
        }
        let started = day.second();
        let small_ones = started.iter().filter(|id| small.contains(id)).count();
        others += started.len() - small_ones;
        if started.contains(&big) {
            // Five have passed it, and then no more.
            assert_eq!(
                day.waiting.iter().filter(|w| w.0.facts.uses_gpu).count(),
                small.len() - 5
            );
            assert!(second <= 1_502, "it started after {second} seconds");
            assert!(others > 20, "jobs without the GPU went on");
            return;
        }
    }
    panic!("it never started");
}

#[test]
fn hundreds_of_jobs_from_one_do_not_block_the_others() {
    let mut day = Day::new(&["level", "turns"], TWO);
    for _ in 0..300 {
        day.submit("many", 20_000, false, 60);
    }
    day.second();
    let mine = day.submit("one", 20_000, false, 60);
    // Two run at once, so it is its turn after the next one of the others.
    assert!(day.until(mine, 200, |_, _| {}) <= 121);
}

/// A GPU job needs a place and memory at the same time. Whenever one of the
/// two is free, the other must not be given away to those behind it.
#[test]
fn a_gpu_job_that_needs_both_a_place_and_memory_gets_its_turn() {
    const DAY_SECS: u64 = 86_400;
    let mut waited = Vec::new();
    // One at a time is the rule for a day after a crash, and as long as macOS
    // does not say how much memory the GPU may use.
    for (slots, need_mb) in [(1, 26_000), (1, 34_000), (2, 26_000), (2, 34_000)] {
        for seed in 0..5 {
            let mut day = Day::new(&["level", "turns"], Gpu { slots, ..TWO });
            let mut dice = Dice(seed);
            let mut big = None;
            let mut secs = DAY_SECS;
            for s in 1..=DAY_SECS {
                // Two small GPU jobs and two without the GPU always wait. All
                // of them have come later, and none runs for eleven minutes.
                for (name, need_mb, gpu, at_least) in
                    [("gpu", 5_000, true, 60), ("cpu", 15_000, false, 200)]
                {
                    let same = |w: &&(Waiting, u64, u64)| {
                        w.0.facts.uses_gpu == gpu && Some(w.0.facts.id) != big
                    };
                    if day.waiting.iter().filter(same).count() < 2 {
                        let lasts = at_least + dice.roll(400);
                        day.submit(&format!("{name} {s}"), need_mb, gpu, lasts);
                    }
                }
                if s == 1_000 {
                    big = Some(day.submit("big", need_mb, true, 60));
                }
                // Writing a start to the ledger takes time, so what is decided
                // after it is later than the start.
                if day.second_with(20).iter().any(|id| Some(*id) == big) {
                    secs = s - 1_000;
                    break;
                }
            }
            println!("{slots} at a time, {need_mb} MB, seed {seed}: {secs} seconds");
            waited.push(secs);
        }
    }
    // From the fifteenth minute on room is kept for it, and those that ran
    // then are gone eleven minutes later.
    let longest = waited.iter().max().unwrap();
    assert!(*longest <= 3_600, "it has waited for {longest} seconds");
}

/// Keeping only what is short right now would let this one wait for ever: while
/// it waits for the one, the other is given away again.
#[test]
fn whoever_needs_several_things_gets_its_turn() {
    // What the one that waits needs: MB, and shares.
    type Kinds = &'static [(&'static str, u32)];
    let wishes: [(u64, Kinds); 5] = [
        (1_000, &[("gpu", 100), ("license", 2)]),
        (30_000, &[("gpu", 60), ("license", 1)]),
        (1_000, &[("gpu", 60), ("license", 2), ("site", 10)]),
        (34_000, &[("site", 10)]),
        (34_000, &[("gpu", 100), ("license", 2), ("site", 10)]),
    ];
    let mut longest = 0;
    for (which, (need_mb, wish)) in wishes.into_iter().enumerate() {
        for seed in 0..12 {
            let mut day = Day::new(&["level", "turns"], Gpu { slots: 4, ..TWO });
            let mut dice = Dice(seed);
            let mut big = None;
            let mut secs = 86_400;
            for s in 1..=86_400_u64 {
                // Of each kind two always wait, each of them newer than the big
                // one, and none runs for more than five minutes.
                for (name, mb, shares) in [
                    ("gpu", 4_000, &[("gpu", 50)][..]),
                    ("license", 3_000, &[("license", 1)]),
                    ("site", 2_000, &[("site", 5)]),
                    ("plain", 9_000, &[]),
                ] {
                    let submitter = |w: &&(Waiting, u64, u64)| w.0.facts.submitter == name;
                    if day.waiting.iter().filter(submitter).count() < 2 {
                        let mut job = with(waits(0, mb), shares);
                        job.facts.uses_gpu = name == "gpu";
                        day.submit_with(name, job, 60 + dice.roll(240));
                    }
                }
                if s == 1_000 {
                    let mut job = with(waits(0, need_mb), wish);
                    job.facts.uses_gpu = job.facts.shares.contains_key("gpu");
                    big = Some(day.submit_with("big", job, 60));
                }
                if day.second_with(20).iter().any(|id| Some(*id) == big) {
                    secs = s - 1_000;
                    break;
                }
            }
            println!("wish {which}, seed {seed}: {secs} seconds");
            longest = longest.max(secs);
        }
    }
    // Its shares are kept after five others at the latest and are its own when
    // those have ended that ran then. After that the same for memory.
    assert!(longest <= 1_800, "it has waited for {longest} seconds");
}

/// Two that have waited long, and each has started to keep what the other one
/// needs as well. Whoever is first in line gets both.
#[test]
fn two_that_want_what_the_other_one_has_kept_do_not_block_each_other() {
    for order in ORDERS {
        for turned in [false, true] {
            let mut day = Day::new(order, TWO);
            for n in 0..2 {
                let old = with(on_gpu(waits(0, 1_000)), &[("license", 1)]);
                day.submit_with(&format!("old {n}"), old, 300);
            }
            day.second();
            // The one needs a bit of the GPU and all licenses, the other the
            // other way round, so they can never run together.
            let mut one = with(waits(0, 1_000), &[("gpu", 60), ("license", 2)]);
            let mut two = with(waits(0, 1_000), &[("gpu", 100), ("license", 1)]);
            (one.shares_kept_ms, two.shares_kept_ms) = (Some(1), Some(2));
            (one.mem_kept_ms, two.mem_kept_ms) = (Some(2), Some(1));
            (one.facts.passed_over, two.facts.passed_over) = (9, 9);
            if turned {
                std::mem::swap(&mut one, &mut two);
            }
            let one = day.submit_with("one", one, 100);
            let two = day.submit_with("two", two, 100);
            let mut both = Vec::new();
            for s in 1..=600 {
                if s % 7 == 0 {
                    day.submit_with(&format!("new {s}"), on_gpu(waits(0, 1_000)), 90);
                    let licensed = with(waits(0, 1_000), &[("license", 1)]);
                    day.submit_with(&format!("other {s}"), licensed, 90);
                }
                let begun = day.second();
                both.extend(begun.into_iter().filter(|id| [one, two].contains(id)));
            }
            both.sort_unstable();
            assert_eq!(both, [one, two], "{order:?} {turned}");
        }
    }
}
