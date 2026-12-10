use crate::*;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

static CALLED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn termination_handler() {
    CALLED.store(true, Ordering::SeqCst);
}

/// Node counts computed inside the Lace worker, checked afterwards on the test thread.
#[derive(Default)]
struct Results {
    a_and_b: usize,
    not_a_or_b: usize,
    identity_holds: bool,
    or_equals_not_nand: bool,
    min_intermediate: usize,
    big_bdd: usize,
    stats: Option<Box<sylvan_stats_t>>,
    empty_vector: MDD,
    empty_set: MDD,
}

unsafe extern "C" fn sylvan_task(context: *mut c_void) {
    unsafe {
        let results = &mut *(context as *mut Results);

        // Check that the basic identity (a & b) <=> !(!a | !b) holds.
        let a = sylvan_ithvar(1);
        let b = sylvan_ithvar(2);

        let not_a = mtbdd_not(a);
        let not_b = mtbdd_not(b);

        let a_and_b = mtbdd_times(a, b);
        let not_a_or_b = mtbdd_not(mtbdd_plus(not_a, not_b));

        results.a_and_b = sylvan_nodecount(a_and_b);
        results.not_a_or_b = sylvan_nodecount(not_a_or_b);
        results.identity_holds = a_and_b == not_a_or_b;
        results.or_equals_not_nand = sylvan_or(a, b) == sylvan_nand(not_a, not_b);

        let mut big_bdd = sylvan_true;
        results.min_intermediate = usize::MAX;
        for i in 1..20 {
            let x = sylvan_ithvar(i);
            let y = sylvan_ithvar(2 * i);
            let x_iff_y = sylvan_xor(x, y);
            big_bdd = sylvan_and(big_bdd, x_iff_y);

            let reported = sylvan_nodecount(big_bdd);
            results.min_intermediate = results.min_intermediate.min(reported);
        }

        results.big_bdd = sylvan_nodecount(big_bdd);

        // The Rust constants of the LDD terminals are the C ones, which bindgen does not export.
        let mut values = [1u32, 2];
        results.empty_vector = lddmc_cube(values.as_mut_ptr(), 0);
        let cube = lddmc_cube(values.as_mut_ptr(), values.len());
        results.empty_set = lddmc_minus(cube, cube);

        let mut stats = Box::new(std::mem::zeroed::<sylvan_stats_t>());
        sylvan_stats_snapshot(&mut *stats);
        results.stats = Some(stats);
    }
}

unsafe extern "C" fn increment(context: *mut c_void) {
    unsafe { *(context as *mut usize) += 1 };
}

/// Joins two increments of the `usize` at `context`, one after the other, on a worker.
unsafe extern "C" fn nested_join(context: *mut c_void) {
    unsafe {
        sylvan_sys_join(
            Some(increment),
            context,
            Some(nothing),
            std::ptr::null_mut(),
        );
        sylvan_sys_join(
            Some(nothing),
            std::ptr::null_mut(),
            Some(increment),
            context,
        );
    }
}

unsafe extern "C" fn nothing(_context: *mut c_void) {}

#[test]
pub fn basic_functionality_test() {
    unsafe {
        lace_start(0, 0); // auto-detect thread count

        // 2^26 = ~64MB, should be enough for this test.
        sylvan_set_limits(1 << 26, 1, 5);
        sylvan_init_package();
        sylvan_init_bdd();
        sylvan_init_ldd();
        sylvan_gc_disable();
        sylvan_register_quit(Some(termination_handler));

        // Sylvan operations must run inside a Lace worker.
        let mut results = Results::default();
        lace_run_callback(
            Some(sylvan_task),
            &mut results as *mut Results as *mut c_void,
        );

        assert_eq!(3, results.a_and_b);
        assert_eq!(3, results.not_a_or_b);
        assert!(results.identity_holds);
        assert!(results.or_equals_not_nand);
        assert!(results.min_intermediate > 0);
        assert_eq!(4091, results.big_bdd);
        assert_eq!(lddmc_true, results.empty_vector);
        assert_eq!(lddmc_false, results.empty_set);

        // Both halves of a join run, each with its own context, from outside and from inside a worker.
        let mut a = 0usize;
        let mut b = 0usize;
        sylvan_sys_join(
            Some(increment),
            &mut a as *mut usize as *mut c_void,
            Some(increment),
            &mut b as *mut usize as *mut c_void,
        );
        assert_eq!((1, 1), (a, b));
        lace_run_callback(Some(nested_join), &mut a as *mut usize as *mut c_void);
        assert_eq!(3, a);

        // The counters are only maintained with the `stats` feature.
        let stats = results.stats.as_ref().unwrap();
        let and_calls = stats.counters[Sylvan_Counters_BDD_AND as usize];
        let nodes_created = stats.counters[Sylvan_Counters_BDD_NODES_CREATED as usize];
        if cfg!(feature = "stats") {
            assert!(and_calls > 0);
            assert!(nodes_created > 0);
        } else {
            assert_eq!(0, and_calls);
            assert_eq!(0, nodes_created);
        }

        sylvan_quit();
        lace_stop();

        assert!(CALLED.load(Ordering::SeqCst));
    }
}
