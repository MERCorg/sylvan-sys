#ifndef SYLVAN_SYS_WRAPPER_H
#define SYLVAN_SYS_WRAPPER_H

#include <sylvan.h>

/*
    The bindings are generated from this header. Everything else is provided by Sylvan
    itself; this header only adds what cannot be expressed from Rust.
*/

typedef void (*lace_callback_t)(void* context);

/**
 * Runs `callback(context)` inside a Lace worker and waits for it to complete. Sylvan
 * operations must be called from within a Lace worker, and Lace tasks can only be defined
 * using C macros. Lace must have been started with `lace_start`, otherwise this aborts.
 */
void lace_run_callback(lace_callback_t callback, void* context);

/**
 * Calls `lddmc_satcount`, converting its `long double` result to `double`.
 */
double sylvan_sys_lddmc_satcount(MDD mdd);

/**
 * Calls `a(context_a)` and `b(context_b)`, in parallel: `b` is spawned as a Lace task that another worker can
 * steal, and `a` runs on the calling worker, after which `b` is synced. This is the `join` of a fork-join pool;
 * while it waits for a stolen task the calling worker can run other tasks. When this returns both have returned,
 * and Lace's SYNC orders everything that `b` did before the return. Can be called from a Lace worker or from any
 * other thread, which then waits for a worker to run it.
 */
void sylvan_sys_join(lace_callback_t a, void* context_a, lace_callback_t b, void* context_b);

/**
 * Runs `callback(context)` once on every Lace worker, with Lace's TOGETHER: all workers start and finish
 * it together. Can be called from a Lace worker or from any other thread.
 */
void sylvan_sys_on_each_worker(lace_callback_t callback, void* context);

/**
 * A saturation event, see `sylvan_sys_lddmc_saturate`.
 */
typedef struct {
    /* The first position that the event reads or writes; it fires on the nodes at this position. */
    size_t top;
    /* The relation meta of the event (as for `lddmc_relprod`) from position `top` on. */
    MDD meta;
    /* The index of the event that is passed to the relation callback. */
    size_t index;
} sylvan_sys_saturation_event;

/**
 * Returns the relation that event `index` fires on `set`, a set at the event's top position, as an
 * owned reference (as `lddmc_ref`), which saturation takes over. `set` is protected by the caller.
 */
typedef MDD (*sylvan_sys_relation_callback_t)(void* context, size_t index, MDD set);

/**
 * Called with the set of states at position 0 that saturation has built so far, which only grows
 * during one call. `set` is protected by the caller.
 */
typedef void (*sylvan_sys_progress_callback_t)(void* context, MDD set);

typedef struct {
    /* The events, sorted on `top`. */
    const sylvan_sys_saturation_event* events;
    size_t count;
    /* Whether the children of a node are saturated in parallel; the callbacks must then be thread safe. */
    int parallel;
    sylvan_sys_relation_callback_t relation;
    /* May be NULL. */
    sylvan_sys_progress_callback_t progress;
    void* context;
} sylvan_sys_saturation;

/**
 * Saturation (van Dijk, Meijer, van de Pol, Multi-core on-the-fly saturation,
 * TACAS 2019): returns the smallest superset of `set` that is closed under
 * every event, computed bottom-up. Before an event fires on a node at its top
 * position the relation callback is asked for the relation to fire, so
 * relations can be learned on the fly.
 *
 * Results are memoized under an epoch that is new for every call, so a call
 * never reuses the results of an earlier one. Results inside one call can miss
 * transitions that a relation gained after they were computed, so callers that
 * learn repeat the call until nothing changes, as mCRL2's `saturate` does
 * internally.
 *
 * Must be called from a Lace worker. The result is unprotected, like the result
 * of every Sylvan operation.
 */
MDD sylvan_sys_lddmc_saturate(const sylvan_sys_saturation* saturation, MDD set);

/**
 * A predecessor saturation event with a fixed transition relation, see
 * `sylvan_sys_lddmc_saturate_predecessors`.
 */
typedef struct {
    /* The first position that the event reads or writes; it fires on the nodes at this position. */
    size_t top;
    /* The relation meta of the event (as for `lddmc_relprev`) from position `top` on. */
    MDD meta;
    /* The transition relation of the event (as for `lddmc_relprev`), protected by the caller. */
    MDD relation;
} sylvan_sys_predecessor_event;

typedef struct {
    /* The events, sorted on `top`. */
    const sylvan_sys_predecessor_event* events;
    size_t count;
    /* Whether the down and right branches of a node are saturated in parallel. */
    int parallel;
    /*
     * Identifies this event/relation set in Sylvan's operation cache. Calls with the same `epoch`
     * share cached entries, so callers must pass a distinct `epoch` whenever `events` (including
     * their `top`, `meta`, or `relation`) change.
     */
    uint64_t epoch;
    /*
     * May be NULL. Called with `context` and the set at position 0 that saturation has built so
     * far, after it was saturated with the deeper events and after every round of firing the
     * events at position 0 that grew it. Every such set is a subset of the result, and they only
     * grow during one call. It is only called when an event has `top == 0`, since otherwise no
     * set at position 0 exists before the call returns. With `parallel` it may be called from
     * any worker, so it must be thread safe. The set is protected by the caller.
     */
    sylvan_sys_progress_callback_t progress;
    void* context;
} sylvan_sys_predecessor_saturation;

/**
 * Constrained predecessor saturation (Zhao and Ciardo, Symbolic CTL model checking of
 * asynchronous systems using constrained saturation, ATVA 2009; recursive formulation after
 * van Dijk, Meijer, van de Pol, TACAS 2019): returns `mu X. set U (constraint cap pre(X))`,
 * the vectors of `set` and those of `constraint` that reach `set` through vectors of
 * `constraint` only, where `pre` takes one step back along any event in `saturation->events`.
 *
 * `set`, `constraint`, and every event's `meta` and `relation` must be protected by the caller
 * for the duration of the call. Results are memoized in Sylvan's operation cache under
 * `(node, constraint, depth, epoch)`.
 *
 * Must be called from a Lace worker. The result is unprotected, like the result of every Sylvan
 * operation.
 */
MDD sylvan_sys_lddmc_saturate_predecessors(
    const sylvan_sys_predecessor_saturation* saturation,
    MDD set,
    MDD constraint);

#endif
