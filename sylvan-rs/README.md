# Overview

This crate provides a safe interface to the list decision diagram (LDD, or MDD)
and binary decision diagram (BDD) operations of
[Sylvan](https://github.com/trolando/sylvan), based on the `sylvan-sys` bindings.
It covers the operations that are used by the [merc](https://github.com/MERCorg/merc)
toolset, not the complete Sylvan interface.

Sylvan has process-global state: one table of nodes, and one pool of Lace worker
threads. This is reflected in the interface. `Sylvan::initialise` returns a
handle, starting the library when it is not running, and an `Ldd` can only be
created from a handle. An `Ldd` is a reference counted root, so it protects its nodes
from garbage collection for as long as it lives.

Every operation runs on a Lace worker, and takes its result under protection
before any garbage collection can run, so an `Ldd` is always valid and can be
shared between threads.

## Safety

This crate contains the unsafe code that is needed to call `sylvan-sys`. Do not
call `sylvan-sys` directly in a program that uses this crate, since that can break
the invariants. The invariants that make the interface safe are:

- Sylvan and Lace run while a `Sylvan` handle exists. They are stopped, joining
  the Lace workers, when the last handle is dropped, but only when no `Ldd` or
  `Bdd` is alive, which the reference tables tell, and no operation runs;
  otherwise they keep running,
  so every set stays valid. A later `Sylvan::initialise` starts them again.
  While they run, a second configuration is ignored. Stopping matters for
  libraries with thread-local state on the workers, such as the term pool of
  mCRL2 when the workers run its rewriter.
- Every Sylvan operation is executed on a Lace worker. Threads outside Lace
  submit one at a time, holding a lock. Garbage collection only runs inside
  submitted work, and only once every worker has reached a safe point, so a
  thread that holds the lock, or a worker outside a safe point, can change the
  reference table without racing a collection.
- An `Ldd` or `Bdd` that is not a constant holds a reference in Sylvan's
  reference table (`lddmc_ref`, `mtbdd_ref`), taken inside the same Lace task
  that computed it. Garbage collection only starts at a safe point inside a
  Sylvan operation, so the freshly computed node cannot be collected before it
  is referenced. The constants are never collected and own no reference.
- Live nodes never move, so their children can be read from any thread without
  the lock.

Sylvan stores a BDD variable in 24 bits, so variables must be below
`MAX_BDD_VARS`. A reference count saturates at about 8.4 million references to
one node; that node is then never collected, and Sylvan is not stopped anymore.

## Minimum Supported Rust Version

We do not maintain an official minimum supported rust version (MSRV), and it may be upgraded at any time when necessary.

## License

This crate is licensed under the `BSL-1.0` license, see the `LICENSE` file in its directory. The `sylvan-sys` crate is licensed under `Apache-2.0`.
