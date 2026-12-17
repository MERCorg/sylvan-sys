use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use sylvan_sys::*;

static GC_COUNT: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn count_gc(_worker: *mut WorkerP, _task: *mut Task) {
    GC_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// Builds an LDD set containing all `vectors` (each of uniform length).
unsafe fn make_set(vectors: &[&[u32]]) -> MDD {
    unsafe {
        let mut set = lddmc_false;
        lddmc_refs_pushptr(&set);
        for v in vectors {
            set = lddmc_union_cube(set, v.as_ptr().cast_mut(), v.len());
        }
        lddmc_refs_popptr(1);
        set
    }
}

/// Progress callback of the tests: appends the vectors of `set` to the `Mutex<Vec<_>>` that
/// `context` points to.
unsafe extern "C" fn record_progress(context: *mut c_void, set: MDD) {
    let reports = unsafe { &*(context as *const std::sync::Mutex<Vec<Vec<Vec<u32>>>>) };
    let vectors = unsafe { to_vectors(set) };
    reports.lock().unwrap().push(vectors);
}

/// Builds a meta LDD from a slice of `LDDMC_META_*` values.
unsafe fn make_meta(values: &[u32]) -> MDD {
    unsafe { lddmc_cube(values.as_ptr().cast_mut(), values.len()) }
}

/// Descends a meta LDD by `top` levels (stripping `top` leading `LDDMC_META_SKIP` entries).
unsafe fn strip_meta(mut meta: MDD, top: usize) -> MDD {
    unsafe {
        for _ in 0..top {
            assert!(meta > lddmc_true);
            assert_eq!(lddmc_getvalue(meta), LDDMC_META_SKIP);
            meta = lddmc_getdown(meta);
        }
        meta
    }
}

/// Enumerates all vectors of `mdd` in lexicographic order.
unsafe fn to_vectors(mdd: MDD) -> Vec<Vec<u32>> {
    unsafe fn rec(mut cur: MDD, prefix: &mut Vec<u32>, out: &mut Vec<Vec<u32>>) {
        unsafe {
            while cur > lddmc_true {
                prefix.push(lddmc_getvalue(cur));
                rec(lddmc_getdown(cur), prefix, out);
                prefix.pop();
                cur = lddmc_getright(cur);
            }
            if cur == lddmc_true {
                out.push(prefix.clone());
            }
        }
    }
    let mut out = Vec::new();
    unsafe { rec(mdd, &mut Vec::new(), &mut out) };
    out
}

/// Naive least fixpoint `mu X. set U (constraint cap pre(X))` using full-depth `lddmc_relprev`.
unsafe fn naive_saturate_predecessors(
    set: MDD,
    constraint: MDD,
    full_events: &[(MDD, MDD)], // (full_meta, relation)
) -> MDD {
    unsafe {
        let mut current = set;
        lddmc_refs_pushptr(&current);
        loop {
            let previous = current;
            for &(meta, rel) in full_events {
                let preds = lddmc_relprev(current, rel, meta, constraint);
                if preds != lddmc_false {
                    lddmc_refs_push(preds);
                    current = lddmc_union(current, preds);
                    lddmc_refs_pop(1);
                }
            }
            if current == previous {
                break;
            }
        }
        lddmc_refs_popptr(1);
        current
    }
}

/// Simple deterministic PRNG (xorshift64*) so tests have no extra dependencies.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

/// Builds a relation meta from position 0 for `read` and `write` sorted deduplicated positions,
/// terminated by `LDDMC_META_END`. Also returns the `top` position (first touched position) and
/// the meta list of `(pos, is_read, is_write)` levels in relation-vector order.
fn build_meta_spec(
    dims: usize,
    read: &[usize],
    write: &[usize],
) -> (Vec<u32>, usize, Vec<(usize, bool)>) {
    let mut meta = Vec::new();
    let mut rel_levels = Vec::new();
    let mut top = None;
    let last = read.iter().chain(write.iter()).copied().max();
    let Some(last) = last else {
        return (vec![LDDMC_META_END], 0, rel_levels);
    };

    for pos in 0..=last.min(dims - 1) {
        let r = read.contains(&pos);
        let w = write.contains(&pos);
        if (r || w) && top.is_none() {
            top = Some(pos);
        }
        match (r, w) {
            (false, false) => meta.push(LDDMC_META_SKIP),
            (true, true) => {
                meta.push(LDDMC_META_READ);
                meta.push(LDDMC_META_WRITE);
                rel_levels.push((pos, true));
                rel_levels.push((pos, false));
            }
            (true, false) => {
                meta.push(LDDMC_META_ONLY_READ);
                rel_levels.push((pos, true));
            }
            (false, true) => {
                meta.push(LDDMC_META_ONLY_WRITE);
                rel_levels.push((pos, false));
            }
        }
    }
    meta.push(LDDMC_META_END);
    (meta, top.unwrap_or(0), rel_levels)
}

unsafe extern "C" fn test_deterministic(_context: *mut c_void) {
    unsafe {
        // 3-dimensional state space:
        // Event A (top = 0): changes pos 0 (0 -> 1) when pos 1 == 0
        //   meta: [READ, WRITE, ONLY_READ, END]
        // Event B (top = 1): changes pos 1 (1 -> 0) and pos 2 (0 -> 1)
        //   meta: [SKIP, READ, WRITE, READ, WRITE, END]
        // Event C (top = 2): changes pos 2 (2 -> 0)
        //   meta: [SKIP, SKIP, READ, WRITE, END]
        //
        // Backward chain from set = {[1, 0, 1], [3, 3, 3]} (note [1, 0, 1] and [3, 3, 3] are NOT in constraint):
        //   [1, 0, 1] <-(A)- [0, 0, 1] <-(B)- [0, 1, 0] <-(C)- [0, 1, 2]
        //   Also [2, 1, 2] -> [2, 1, 0] -> [2, 0, 1] (blocked if [2, 0, 1] is omitted from constraint)
        let meta_a_full = lddmc_ref(make_meta(&[
            LDDMC_META_READ,
            LDDMC_META_WRITE,
            LDDMC_META_ONLY_READ,
            LDDMC_META_END,
        ]));
        let rel_a = lddmc_ref(make_set(&[&[0, 1, 0], &[0, 2, 0]]));

        let meta_b_full = lddmc_ref(make_meta(&[
            LDDMC_META_SKIP,
            LDDMC_META_READ,
            LDDMC_META_WRITE,
            LDDMC_META_READ,
            LDDMC_META_WRITE,
            LDDMC_META_END,
        ]));
        let rel_b = lddmc_ref(make_set(&[&[1, 0, 0, 1]]));

        let meta_c_full = lddmc_ref(make_meta(&[
            LDDMC_META_SKIP,
            LDDMC_META_SKIP,
            LDDMC_META_READ,
            LDDMC_META_WRITE,
            LDDMC_META_END,
        ]));
        let rel_c = lddmc_ref(make_set(&[&[2, 0]]));

        let meta_a = lddmc_ref(strip_meta(meta_a_full, 0));
        let meta_b = lddmc_ref(strip_meta(meta_b_full, 1));
        let meta_c = lddmc_ref(strip_meta(meta_c_full, 2));

        let set = lddmc_ref(make_set(&[&[1, 0, 1], &[3, 3, 3]]));
        // Note: [1, 0, 1] and [3, 3, 3] are NOT in constraint; [0, 1, 0], [0, 0, 1], [0, 1, 2] ARE.
        // Also [2, 1, 2] and [2, 1, 0] are in constraint, while [2, 0, 1] is NOT, so [2, 1, *] must NOT be reached.
        let constraint = lddmc_ref(make_set(&[
            &[0, 0, 1],
            &[0, 1, 0],
            &[0, 1, 2],
            &[2, 1, 0],
            &[2, 1, 2],
        ]));

        let full_events = [
            (meta_a_full, rel_a),
            (meta_b_full, rel_b),
            (meta_c_full, rel_c),
        ];
        let expected = lddmc_ref(naive_saturate_predecessors(set, constraint, &full_events));
        assert_eq!(
            to_vectors(expected),
            vec![
                vec![0, 0, 1],
                vec![0, 1, 0],
                vec![0, 1, 2],
                vec![1, 0, 1],
                vec![3, 3, 3],
            ]
        );

        let events = [
            sylvan_sys_predecessor_event {
                top: 0,
                meta: meta_a,
                relation: rel_a,
            },
            sylvan_sys_predecessor_event {
                top: 1,
                meta: meta_b,
                relation: rel_b,
            },
            sylvan_sys_predecessor_event {
                top: 2,
                meta: meta_c,
                relation: rel_c,
            },
        ];

        for parallel in [0, 1] {
            let sat = sylvan_sys_predecessor_saturation {
                events: events.as_ptr(),
                count: events.len(),
                parallel,
                epoch: 1,
                progress: None,
                context: std::ptr::null_mut(),
            };
            let actual = sylvan_sys_lddmc_saturate_predecessors(&sat, set, constraint);
            assert_eq!(actual, expected, "parallel={parallel}");

            // Repeat with the same epoch (cache hit path).
            let cached = sylvan_sys_lddmc_saturate_predecessors(&sat, set, constraint);
            assert_eq!(cached, expected, "cached parallel={parallel}");

            // Edge cases: empty set, empty constraint, empty events.
            assert_eq!(
                sylvan_sys_lddmc_saturate_predecessors(&sat, lddmc_false, constraint),
                lddmc_false
            );
            assert_eq!(
                sylvan_sys_lddmc_saturate_predecessors(&sat, set, lddmc_false),
                set
            );
            let empty_sat = sylvan_sys_predecessor_saturation {
                events: std::ptr::null(),
                count: 0,
                parallel,
                epoch: 1,
                progress: None,
                context: std::ptr::null_mut(),
            };
            assert_eq!(
                sylvan_sys_lddmc_saturate_predecessors(&empty_sat, set, constraint),
                set
            );
        }

        // Epoch isolation: drop Event C with a fresh epoch -> [0, 1, 2] must no longer be reached.
        let fewer_events = [events[0], events[1]];
        let sat_epoch2 = sylvan_sys_predecessor_saturation {
            events: fewer_events.as_ptr(),
            count: fewer_events.len(),
            parallel: 1,
            epoch: 2,
            progress: None,
            context: std::ptr::null_mut(),
        };
        let actual_epoch2 = sylvan_sys_lddmc_saturate_predecessors(&sat_epoch2, set, constraint);
        assert_eq!(
            to_vectors(actual_epoch2),
            vec![vec![0, 0, 1], vec![0, 1, 0], vec![1, 0, 1], vec![3, 3, 3]]
        );

        // Copy-node relation test: event copies pos 0 and updates pos 2 (0 -> 1).
        let meta_copy_full = lddmc_ref(make_meta(&[
            LDDMC_META_READ,
            LDDMC_META_WRITE,
            LDDMC_META_SKIP,
            LDDMC_META_READ,
            LDDMC_META_WRITE,
            LDDMC_META_END,
        ]));
        let tail = lddmc_ref(make_set(&[&[0, 1]]));
        let rel_copy_inner = lddmc_ref(lddmc_make_copynode(tail, lddmc_false));
        let rel_copy = lddmc_ref(lddmc_make_copynode(rel_copy_inner, lddmc_false));
        let copy_set = lddmc_ref(make_set(&[&[0, 5, 1], &[2, 5, 1]]));
        let copy_constraint = lddmc_ref(make_set(&[&[0, 5, 0], &[1, 5, 0], &[2, 5, 0]]));
        let copy_event = [sylvan_sys_predecessor_event {
            top: 0,
            meta: meta_copy_full,
            relation: rel_copy,
        }];
        let copy_sat = sylvan_sys_predecessor_saturation {
            events: copy_event.as_ptr(),
            count: 1,
            parallel: 1,
            epoch: 3,
            progress: None,
            context: std::ptr::null_mut(),
        };
        let copy_actual =
            sylvan_sys_lddmc_saturate_predecessors(&copy_sat, copy_set, copy_constraint);
        let copy_expected =
            naive_saturate_predecessors(copy_set, copy_constraint, &[(meta_copy_full, rel_copy)]);
        assert_eq!(copy_actual, copy_expected);
        assert_eq!(
            to_vectors(copy_actual),
            vec![vec![0, 5, 0], vec![0, 5, 1], vec![2, 5, 0], vec![2, 5, 1]]
        );

        // Progress: with a fresh epoch (a cache hit at the root reports nothing), every reported set
        // is a subset of the result, the reports only grow, and the last one is the result.
        for (parallel, epoch) in [(0, 4), (1, 5)] {
            let mut reports: std::sync::Mutex<Vec<Vec<Vec<u32>>>> =
                std::sync::Mutex::new(Vec::new());
            let sat = sylvan_sys_predecessor_saturation {
                events: events.as_ptr(),
                count: events.len(),
                parallel,
                epoch,
                progress: Some(record_progress),
                context: (&mut reports as *mut std::sync::Mutex<Vec<Vec<Vec<u32>>>>).cast(),
            };
            let actual = sylvan_sys_lddmc_saturate_predecessors(&sat, set, constraint);
            assert_eq!(actual, expected, "progress parallel={parallel}");

            let reports = reports.into_inner().unwrap();
            let result = to_vectors(expected);
            assert!(
                !reports.is_empty(),
                "no progress reported, parallel={parallel}"
            );
            for (index, report) in reports.iter().enumerate() {
                assert!(
                    report.iter().all(|vector| result.contains(vector)),
                    "report {index} is not a subset of the result, parallel={parallel}"
                );
                if index > 0 {
                    let previous = &reports[index - 1];
                    assert!(
                        previous.iter().all(|vector| report.contains(vector)),
                        "report {index} does not contain report {}, parallel={parallel}",
                        index - 1
                    );
                }
            }
            assert_eq!(
                reports.last(),
                Some(&result),
                "last report, parallel={parallel}"
            );
        }

        for mdd in [
            meta_a_full,
            rel_a,
            meta_b_full,
            rel_b,
            meta_c_full,
            rel_c,
            meta_a,
            meta_b,
            meta_c,
            set,
            constraint,
            expected,
            meta_copy_full,
            tail,
            rel_copy_inner,
            rel_copy,
            copy_set,
            copy_constraint,
        ] {
            lddmc_deref(mdd);
        }
    }
}

unsafe extern "C" fn test_random_differential(_context: *mut c_void) {
    unsafe {
        let mut rng = Rng(0x00C0_FFEE_CAFE_1234);

        for trial in 0..40usize {
            let dims = 3 + rng.gen_range(3); // 3..=5
            let domain = 3 + rng.gen_range(2); // 3..=4
            let num_groups = 1 + rng.gen_range(6); // 1..=6

            // Generate random transition groups with arbitrary read/write subsets.
            let mut full_metas = Vec::with_capacity(num_groups);
            let mut stripped_metas = Vec::with_capacity(num_groups);
            let mut relations = Vec::with_capacity(num_groups);
            let mut tops = Vec::with_capacity(num_groups);

            for _ in 0..num_groups {
                let mut read = Vec::new();
                let mut write = Vec::new();
                for pos in 0..dims {
                    match rng.gen_range(4) {
                        0 => {}
                        1 => {
                            read.push(pos);
                            write.push(pos);
                        }
                        2 => read.push(pos),
                        _ => write.push(pos),
                    }
                }
                let (meta_vec, top, rel_levels) = build_meta_spec(dims, &read, &write);
                let full_meta = lddmc_ref(make_meta(&meta_vec));
                let stripped = lddmc_ref(strip_meta(full_meta, top));

                let num_transitions = rng.gen_range(12);
                let mut rel = lddmc_false;
                lddmc_refs_pushptr(&rel);
                let mut cube = vec![0u32; rel_levels.len()];
                for _ in 0..num_transitions {
                    for slot in &mut cube {
                        *slot = rng.gen_range(domain) as u32;
                    }
                    rel = lddmc_union_cube(rel, cube.as_ptr().cast_mut(), cube.len());
                }
                lddmc_refs_popptr(1);
                let rel = lddmc_ref(rel);

                full_metas.push(full_meta);
                stripped_metas.push(stripped);
                relations.push(rel);
                tops.push(top);
            }

            let mut order: Vec<usize> = (0..num_groups).collect();
            order.sort_by_key(|&i| tops[i]);

            let full_events: Vec<(MDD, MDD)> = order
                .iter()
                .map(|&i| (full_metas[i], relations[i]))
                .collect();
            let sat_events: Vec<sylvan_sys_predecessor_event> = order
                .iter()
                .map(|&i| sylvan_sys_predecessor_event {
                    top: tops[i],
                    meta: stripped_metas[i],
                    relation: relations[i],
                })
                .collect();

            // Run several (set, constraint) pairs sharing the same epoch to exercise cache reuse.
            let epoch = 100u64 + trial as u64;

            for pair in 0..4usize {
                let mut set = lddmc_false;
                lddmc_refs_pushptr(&set);
                let mut vec_buf = vec![0u32; dims];
                for _ in 0..rng.gen_range(10) {
                    for v in &mut vec_buf {
                        *v = rng.gen_range(domain) as u32;
                    }
                    set = lddmc_union_cube(set, vec_buf.as_ptr().cast_mut(), dims);
                }
                lddmc_refs_popptr(1);
                let set = lddmc_ref(set);

                let mut constraint = lddmc_false;
                lddmc_refs_pushptr(&constraint);
                for _ in 0..rng.gen_range(30) {
                    for v in &mut vec_buf {
                        *v = rng.gen_range(domain) as u32;
                    }
                    constraint = lddmc_union_cube(constraint, vec_buf.as_ptr().cast_mut(), dims);
                }
                lddmc_refs_popptr(1);
                let constraint = lddmc_ref(constraint);

                let expected =
                    lddmc_ref(naive_saturate_predecessors(set, constraint, &full_events));

                for parallel in [0, 1] {
                    let sat = sylvan_sys_predecessor_saturation {
                        events: sat_events.as_ptr(),
                        count: sat_events.len(),
                        parallel,
                        epoch,
                        progress: None,
                        context: std::ptr::null_mut(),
                    };
                    let actual = sylvan_sys_lddmc_saturate_predecessors(&sat, set, constraint);
                    assert_eq!(
                        actual, expected,
                        "mismatch at trial={trial}, pair={pair}, parallel={parallel}"
                    );
                }

                lddmc_deref(expected);
                lddmc_deref(constraint);
                lddmc_deref(set);
            }

            for mdd in full_metas
                .into_iter()
                .chain(stripped_metas)
                .chain(relations)
            {
                lddmc_deref(mdd);
            }
        }
    }
}

unsafe extern "C" fn test_gc_stress(_context: *mut c_void) {
    unsafe {
        let mut rng = Rng(0xDEAD_BEEF_9876);
        let dims = 5usize;
        let domain = 6usize;

        // Build a richer multi-level transition system and run many saturation calls under a
        // tight node table so garbage collection fires repeatedly mid-saturation.
        for trial in 0..15usize {
            let num_groups = 8usize;
            let mut full_metas = Vec::with_capacity(num_groups);
            let mut stripped_metas = Vec::with_capacity(num_groups);
            let mut relations = Vec::with_capacity(num_groups);
            let mut tops = Vec::with_capacity(num_groups);

            for g in 0..num_groups {
                let top_target = g % dims;
                let mut read = vec![top_target];
                let mut write = vec![top_target];
                if top_target + 1 < dims && rng.gen_range(2) == 0 {
                    read.push(top_target + 1);
                    if rng.gen_range(2) == 0 {
                        write.push(top_target + 1);
                    }
                }
                let (meta_vec, top, rel_levels) = build_meta_spec(dims, &read, &write);
                let full_meta = lddmc_ref(make_meta(&meta_vec));
                let stripped = lddmc_ref(strip_meta(full_meta, top));

                let mut rel = lddmc_false;
                lddmc_refs_pushptr(&rel);
                let mut cube = vec![0u32; rel_levels.len()];
                for _ in 0..20 {
                    for slot in &mut cube {
                        *slot = rng.gen_range(domain) as u32;
                    }
                    rel = lddmc_union_cube(rel, cube.as_ptr().cast_mut(), cube.len());
                }
                lddmc_refs_popptr(1);
                let rel = lddmc_ref(rel);

                full_metas.push(full_meta);
                stripped_metas.push(stripped);
                relations.push(rel);
                tops.push(top);
            }

            let mut order: Vec<usize> = (0..num_groups).collect();
            order.sort_by_key(|&i| tops[i]);
            let full_events: Vec<(MDD, MDD)> = order
                .iter()
                .map(|&i| (full_metas[i], relations[i]))
                .collect();
            let sat_events: Vec<sylvan_sys_predecessor_event> = order
                .iter()
                .map(|&i| sylvan_sys_predecessor_event {
                    top: tops[i],
                    meta: stripped_metas[i],
                    relation: relations[i],
                })
                .collect();

            let mut vec_buf = vec![0u32; dims];
            let mut set = lddmc_false;
            lddmc_refs_pushptr(&set);
            for _ in 0..30 {
                for v in &mut vec_buf {
                    *v = rng.gen_range(domain) as u32;
                }
                set = lddmc_union_cube(set, vec_buf.as_ptr().cast_mut(), dims);
            }
            lddmc_refs_popptr(1);
            let set = lddmc_ref(set);

            let mut constraint = lddmc_false;
            lddmc_refs_pushptr(&constraint);
            for _ in 0..250 {
                for v in &mut vec_buf {
                    *v = rng.gen_range(domain) as u32;
                }
                constraint = lddmc_union_cube(constraint, vec_buf.as_ptr().cast_mut(), dims);
            }
            lddmc_refs_popptr(1);
            let constraint = lddmc_ref(constraint);

            let sat = sylvan_sys_predecessor_saturation {
                events: sat_events.as_ptr(),
                count: sat_events.len(),
                parallel: 1,
                epoch: 1000 + trial as u64,
                progress: None,
                context: std::ptr::null_mut(),
            };
            let actual = lddmc_ref(sylvan_sys_lddmc_saturate_predecessors(
                &sat, set, constraint,
            ));
            let expected = lddmc_ref(naive_saturate_predecessors(set, constraint, &full_events));
            assert_eq!(actual, expected, "gc stress mismatch at trial={trial}");

            lddmc_deref(expected);
            lddmc_deref(actual);
            lddmc_deref(constraint);
            lddmc_deref(set);
            for mdd in full_metas
                .into_iter()
                .chain(stripped_metas)
                .chain(relations)
            {
                lddmc_deref(mdd);
            }
        }
    }
}

#[test]
fn constrained_predecessor_saturation_tests() {
    unsafe {
        lace_start(2, 0);

        // Keep memory limits modest and leave GC enabled so GC safety is exercised as well.
        sylvan_set_limits(1 << 24, 1, 5);
        sylvan_init_package();
        sylvan_init_ldd();

        lace_run_callback(Some(test_deterministic), std::ptr::null_mut());
        lace_run_callback(Some(test_random_differential), std::ptr::null_mut());

        // Verify that quitting and re-initializing Sylvan cleanly resets the cached opids,
        // and run GC stress with a tiny initial table (1 << 21 cap, initial ratio 7).
        sylvan_quit();

        sylvan_set_limits(1 << 21, 1, 7);
        sylvan_init_package();
        sylvan_init_ldd();
        GC_COUNT.store(0, Ordering::Relaxed);
        sylvan_gc_hook_pregc(Some(count_gc));

        lace_run_callback(Some(test_deterministic), std::ptr::null_mut());
        lace_run_callback(Some(test_gc_stress), std::ptr::null_mut());

        assert!(
            GC_COUNT.load(Ordering::Relaxed) > 0,
            "expected GC to trigger during GC stress test"
        );

        sylvan_quit();
        lace_stop();
    }
}
