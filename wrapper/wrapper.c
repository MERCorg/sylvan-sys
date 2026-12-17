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

VOID_TASK_4(sylvan_sys_join_task, lace_callback_t, a, void*, context_a, lace_callback_t, b, void*, context_b)
{
    SPAWN(lace_run_callback_task, b, context_b);
    a(context_a);
    SYNC(lace_run_callback_task);
}

void sylvan_sys_join(lace_callback_t a, void* context_a, lace_callback_t b, void* context_b) {
    RUN(sylvan_sys_join_task, a, context_a, b, context_b);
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

/*
 * Cache operation ids for constrained predecessor saturation: `opid` caches saturation at a
 * position that has events (and below), while `below_opid` caches saturation with only deeper
 * events (used both when `depth < top` and for the `saturate_below` calls from `depth == top`).
 * Both are reset when Sylvan quits, just like `sylvan_sys_saturate_opid`.
 */
static _Atomic(uint64_t) sylvan_sys_sat_pred_opid = 0;
static _Atomic(uint64_t) sylvan_sys_sat_pred_below_opid = 0;

static void sylvan_sys_sat_pred_quit(void)
{
    atomic_store(&sylvan_sys_sat_pred_opid, 0);
    atomic_store(&sylvan_sys_sat_pred_below_opid, 0);
}

static void sylvan_sys_sat_pred_get_opids(uint64_t* opid, uint64_t* below_opid)
{
    uint64_t id = atomic_load(&sylvan_sys_sat_pred_opid);
    if (id == 0) {
        uint64_t fresh = cache_next_opid();
        if (atomic_compare_exchange_strong(&sylvan_sys_sat_pred_opid, &id, fresh)) {
            sylvan_register_quit(sylvan_sys_sat_pred_quit);
            id = fresh;
        }
    }
    uint64_t below = atomic_load(&sylvan_sys_sat_pred_below_opid);
    if (below == 0) {
        uint64_t fresh = cache_next_opid();
        if (atomic_compare_exchange_strong(&sylvan_sys_sat_pred_below_opid, &below, fresh)) {
            below = fresh;
        }
    }
    *opid = id;
    *below_opid = below;
}

typedef struct {
    const sylvan_sys_predecessor_saturation* sat;
    uint64_t opid;
    uint64_t below_opid;
} sylvan_sys_sat_pred_ctx;

/*
 * Returns `mu X. set U (constraint cap pre(X))` at position `depth`, where `pre` uses the
 * events `first..count`, all having `top >= depth`.
 */
TASK_5(MDD, sylvan_sys_sat_pred_task, const sylvan_sys_sat_pred_ctx*, ctx, MDD, set, MDD, constraint, size_t, first, size_t, depth)
{
    const sylvan_sys_predecessor_saturation* sat = ctx->sat;
    // Terminals are fixed points, an empty constraint admits no predecessors, and when no
    // events remain there is nothing to fire.
    if (set <= lddmc_true || constraint <= lddmc_true || first == sat->count) return set;

    sylvan_gc_test();

    assert(!lddmc_iscopy(set) && !lddmc_iscopy(constraint));
    const size_t top = sat->events[first].top;
    assert(depth <= top);

    if (depth < top) {
        // No event fires at this position, so values of `constraint` smaller than the first
        // value of `set` cannot match any value in `set`.
        const uint32_t qv = lddmc_getvalue(set);
        while (constraint > lddmc_true && lddmc_getvalue(constraint) < qv) {
            constraint = lddmc_getright(constraint);
        }
        if (constraint <= lddmc_true) return set;
    }

    // `MDD` uses only the low 40 bits, so `depth` (up to 2^24 - 1) fits in the upper 24 bits
    // of the second cache operand, letting the whole key fit in a single 32-byte cache bucket.
    assert((set >> 40) == 0 && (constraint >> 40) == 0);
    const uint64_t opid = (depth == top) ? ctx->opid : ctx->below_opid;
    const int use_cache = (depth < (UINT64_C(1) << 24));
    const uint64_t key_c = constraint | ((uint64_t)depth << 40);

    MDD result;
    if (use_cache && cache_get3(opid, set, key_c, sat->epoch, &result)) return result;

    MDD original = set;
    lddmc_refs_pushptr(&original);

    if (depth == top) {
        // The events that fire at this position.
        size_t n = 1;
        while (first + n < sat->count && sat->events[first + n].top == top) n++;

        // Only here is `set` the whole set at position 0 (the right siblings at `depth < top`
        // are parts of it), so progress is reported from this branch only.
        const int report = (depth == 0 && sat->progress != NULL);

        lddmc_refs_pushptr(&set);
        if (first + n < sat->count) {
            set = CALL(sylvan_sys_sat_pred_task, ctx, set, constraint, first + n, depth);
        }
        if (report) sat->progress(sat->context, set);

        // Fire the events of this position until nothing changes, re-saturating with the
        // deeper events whenever a round grows `set`.
        MDD previous = lddmc_false;
        lddmc_refs_pushptr(&previous);
        for (;;) {
            previous = set;
            for (size_t i = 0; i < n; i++) {
                const sylvan_sys_predecessor_event* event = &sat->events[first + i];
                MDD predecessors = CALL(lddmc_relprev, set, event->relation, event->meta, constraint);
                if (predecessors != lddmc_false) {
                    lddmc_refs_push(predecessors);
                    set = CALL(lddmc_union, set, predecessors);
                    lddmc_refs_pop(1);
                }
            }
            if (set == previous) break;
            if (first + n < sat->count) {
                set = CALL(sylvan_sys_sat_pred_task, ctx, set, constraint, first + n, depth);
            }
            if (report) sat->progress(sat->context, set);
        }
        lddmc_refs_popptr(2);
        result = set;
    } else {
        const uint32_t qv = lddmc_getvalue(original);
        const uint32_t cv = lddmc_getvalue(constraint);
        const MDD q_down = lddmc_getdown(original);
        const MDD q_right = lddmc_getright(original);

        if (qv < cv) {
            // `qv` is absent from `constraint`, so `q_down` cannot gain predecessors.
            MDD right = CALL(sylvan_sys_sat_pred_task, ctx, q_right, constraint, first, depth);
            result = (right == q_right) ? original : lddmc_makenode(qv, q_down, right);
        } else {
            assert(qv == cv);
            const MDD c_down = lddmc_getdown(constraint);
            const MDD c_right = lddmc_getright(constraint);
            MDD down, right;
            if (sat->parallel) {
                lddmc_refs_spawn(SPAWN(sylvan_sys_sat_pred_task, ctx, q_right, c_right, first, depth));
                down = lddmc_refs_push(CALL(sylvan_sys_sat_pred_task, ctx, q_down, c_down, first, depth + 1));
                right = lddmc_refs_sync(SYNC(sylvan_sys_sat_pred_task));
                lddmc_refs_pop(1);
            } else {
                right = lddmc_refs_push(CALL(sylvan_sys_sat_pred_task, ctx, q_right, c_right, first, depth));
                down = CALL(sylvan_sys_sat_pred_task, ctx, q_down, c_down, first, depth + 1);
                lddmc_refs_pop(1);
            }
            result = (down == q_down && right == q_right) ? original : lddmc_makenode(qv, down, right);
        }
    }

    if (use_cache) {
        cache_put3(opid, original, key_c, sat->epoch, result);
    }
    lddmc_refs_popptr(1);
    return result;
}

MDD sylvan_sys_lddmc_saturate_predecessors(
    const sylvan_sys_predecessor_saturation* saturation,
    MDD set,
    MDD constraint)
{
    for (size_t i = 1; i < saturation->count; i++) {
        if (saturation->events[i - 1].top > saturation->events[i].top) {
            fprintf(stderr, "sylvan_sys_lddmc_saturate_predecessors: the events must be sorted on their top position.\n");
            abort();
        }
    }
    if (set <= lddmc_true || constraint <= lddmc_true || saturation->count == 0) {
        return set;
    }
    uint64_t opid, below_opid;
    sylvan_sys_sat_pred_get_opids(&opid, &below_opid);
    sylvan_sys_sat_pred_ctx ctx = {
        .sat = saturation,
        .opid = opid,
        .below_opid = below_opid,
    };
    return RUN(sylvan_sys_sat_pred_task, &ctx, set, constraint, 0, 0);
}
