#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <wrapper.h>
#include <sylvan_cache.h>

// The Rust constants in `src/lib.rs` assume that ZDDs use complement edges.
static_assert(zdd_true == UINT64_C(0x8000000000000000), "ZDD_COMPLEMENT_EDGES must be enabled");

VOID_TASK_2(lace_run_callback_task, lace_callback_t, callback, void*, context)
{
    callback(context);
}

void lace_run_callback(lace_callback_t callback, void* context) {
    if (callback == NULL) {
        return;
    }

    if (!lace_is_running()) {
        // Otherwise the task is queued, and waits forever for a worker.
        fprintf(stderr, "lace_run_callback: Lace has not been started, call lace_start first.\n");
        abort();
    }
    
    RUN(lace_run_callback_task, callback, context);
}

double sylvan_sys_lddmc_satcount(MDD mdd) {
    return (double)lddmc_satcount(mdd);
}

VOID_TASK_3(sylvan_sys_index_task, sylvan_sys_index_callback_t, callback, void*, context, size_t, index)
{
    callback(context, index);
}

VOID_TASK_2(sylvan_sys_join_task, sylvan_sys_index_callback_t, callback, void*, context)
{
    SPAWN(sylvan_sys_index_task, callback, context, 1);
    callback(context, 0);
    SYNC(sylvan_sys_index_task);
}

void sylvan_sys_join(sylvan_sys_index_callback_t callback, void* context) {
    RUN(sylvan_sys_join_task, callback, context);
}

VOID_TASK_2(sylvan_sys_on_each_worker_task, lace_callback_t, callback, void*, context)
{
    callback(context);
}

void sylvan_sys_on_each_worker(lace_callback_t callback, void* context) {
    TOGETHER(sylvan_sys_on_each_worker_task, callback, context);
}

/*
 * The cache operation id of saturation. Sylvan hands out operation ids from a counter that starts again
 * when Sylvan restarts, so the id is allocated once per run of Sylvan and forgotten when it quits;
 * otherwise it could equal the id of another operation after a restart.
 */
static _Atomic(uint64_t) sylvan_sys_saturate_opid = 0;

/*
 * Distinguishes the calls of saturation in the cache keys, since the relations can change between
 * calls. It is never reset, so keys of different calls never collide, also not across restarts.
 */
static _Atomic(uint64_t) sylvan_sys_saturate_epoch = 0;

static void sylvan_sys_saturate_quit(void)
{
    atomic_store(&sylvan_sys_saturate_opid, 0);
}

/* Returns the operation id of saturation, allocating it on the first call after Sylvan started. */
static uint64_t sylvan_sys_saturate_get_opid(void)
{
    uint64_t opid = atomic_load(&sylvan_sys_saturate_opid);
    if (opid != 0) return opid;

    uint64_t fresh = cache_next_opid();
    if (atomic_compare_exchange_strong(&sylvan_sys_saturate_opid, &opid, fresh)) {
        // Only the thread that installed the id registers the reset, so it is registered once per run.
        sylvan_register_quit(sylvan_sys_saturate_quit);
        return fresh;
    }
    // Another worker installed an id first; `opid` now holds it, and `fresh` is not used.
    return opid;
}

/*
 * Returns the saturation of `set`, a set at position `depth`, with the events `first..count`, which
 * all have `top >= depth`.
 */
TASK_6(MDD, sylvan_sys_saturate_task, const sylvan_sys_saturation*, sat, uint64_t, opid, uint64_t, epoch, MDD, set, size_t, first, size_t, depth)
{
    if (set == lddmc_false) return lddmc_false;
    if (first == sat->count) return set;
    // Every event touches a position at or below `depth`, so the vectors are longer than `depth`.
    assert(set != lddmc_true);

    sylvan_gc_test();

    MDD result;
    if (cache_get3(opid, set, first, epoch, &result)) return result;

    MDD original = set;
    lddmc_refs_pushptr(&original);

    const size_t top = sat->events[first].top;
    assert(depth <= top);
    if (depth == top) {
        // The events that fire at this position.
        size_t n = 1;
        while (first + n < sat->count && sat->events[first + n].top == top) n++;

        // Until nothing changes: saturate with the deeper events, then fire every event of this
        // position once, each on the result of the previous one.
        MDD previous = lddmc_false;
        lddmc_refs_pushptr(&set);
        lddmc_refs_pushptr(&previous);
        while (previous != set) {
            previous = set;
            set = CALL(sylvan_sys_saturate_task, sat, opid, epoch, set, first + n, depth);
            if (depth == 0 && sat->progress != NULL) sat->progress(sat->context, set);
            for (size_t i = 0; i < n; i++) {
                const sylvan_sys_saturation_event* event = &sat->events[first + i];
                // Take over the owned reference; no garbage collection can start in between.
                MDD relation = lddmc_refs_push(sat->relation(sat->context, event->index, set));
                lddmc_deref(relation);
                // A separate product and union instead of `lddmc_relprod_union` (as mCRL2 does), whose
                // cache key contains the growing set: this was 15-30% faster on the larger fixtures.
                MDD successors = lddmc_refs_push(CALL(lddmc_relprod, set, relation, event->meta));
                set = CALL(lddmc_union, set, successors);
                lddmc_refs_pop(2);
            }
            if (depth == 0 && sat->progress != NULL && set != previous) sat->progress(sat->context, set);
        }
        lddmc_refs_popptr(2);
        result = set;
    } else if (sat->parallel) {
        lddmc_refs_spawn(SPAWN(sylvan_sys_saturate_task, sat, opid, epoch, lddmc_getright(set), first, depth));
        MDD down = lddmc_refs_push(CALL(sylvan_sys_saturate_task, sat, opid, epoch, lddmc_getdown(set), first, depth + 1));
        MDD right = lddmc_refs_sync(SYNC(sylvan_sys_saturate_task));
        lddmc_refs_pop(1);
        result = lddmc_makenode(lddmc_getvalue(set), down, right);
    } else {
        MDD right = lddmc_refs_push(CALL(sylvan_sys_saturate_task, sat, opid, epoch, lddmc_getright(set), first, depth));
        MDD down = lddmc_refs_push(CALL(sylvan_sys_saturate_task, sat, opid, epoch, lddmc_getdown(set), first, depth + 1));
        lddmc_refs_pop(2);
        result = lddmc_makenode(lddmc_getvalue(set), down, right);
    }

    cache_put3(opid, original, first, epoch, result);
    lddmc_refs_popptr(1);
    return result;
}

MDD sylvan_sys_lddmc_saturate(const sylvan_sys_saturation* saturation, MDD set) {
    for (size_t i = 1; i < saturation->count; i++) {
        if (saturation->events[i - 1].top > saturation->events[i].top) {
            fprintf(stderr, "sylvan_sys_lddmc_saturate: the events must be sorted on their top position.\n");
            abort();
        }
    }
    uint64_t opid = sylvan_sys_saturate_get_opid();
    // A new epoch for every call: the relations may have changed since the previous one.
    uint64_t epoch = atomic_fetch_add(&sylvan_sys_saturate_epoch, 1) + 1;
    return RUN(sylvan_sys_saturate_task, saturation, opid, epoch, set, 0, 0);
}
