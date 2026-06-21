//! Reproduction for GHSA-hhw2-pqhf-vmx2
//!
//! Unsoundness in actix-utils custom `Cell<T>` wrapper:
//!   - `Cell::get_mut_unsafe(&self) -> &mut T` takes a shared reference
//!     but returns an exclusive (&mut) reference, enabling aliased
//!     mutable access through cloned `Rc<UnsafeCell<T>>` handles.
//!   - `Waiter::clone()` calls `get_mut_unsafe()` to insert into the
//!     shared `Slab` while other `Waiter`/`Condition` instances hold
//!     references to the same `Slab`, which can cause reallocation
//!     and invalidate existing pointers.
//!   - `Waiter::poll()` calls `get_unchecked_mut(token)` on the slab
//!     without bounds checking; a stale token (e.g. from a dropped
//!     or reallocated slab entry) causes out-of-bounds / use-after-free.
//!
//! ## How to run
//!
//! ```sh
//! # Standard test — shows the aliasing path compiles & runs:
//! cargo test -p actix-utils --test repro_ghsa_hhw2_pqhf_vmx2
//!
//! # Miri (detects the undefined behaviour):
//! cargo +nightly miri test -p actix-utils --test repro_ghsa_hhw2_pqhf_vmx2
//! ```
//!
//! Under Miri, the **unit tests** in `cell.rs` detect the UB directly:
//! ```sh
//! cargo +nightly miri test -p actix-utils cell::tests
//! ```
//! Miri reports:
//!   "Undefined Behavior: trying to retag from <TAG> for SharedReadWrite
//!    permission … but that tag does not exist in the borrow stack"
//!
//! The integration tests below exercise the same unsound paths through
//! the public Condition/Waiter API but cannot run under Miri because
//! actix-rt uses epoll (unsupported by Miri). They still demonstrate the
//! vulnerable code paths and pass as normal `cargo test`.

use std::future::Future;
use std::pin::Pin;
use std::task::Poll;

use actix_utils::condition::Condition;
use futures_util::future::lazy;

// ---------------------------------------------------------------------------
// Test 1: Demonstrate aliased mutable references through Waiter::clone()
//
// Waiter::clone() internally calls Cell::get_mut_unsafe() on the shared
// inner state to insert a new slab entry. Because Cell wraps
// Rc<UnsafeCell<T>>, multiple clones share the same allocation. Calling
// get_mut_unsafe() on one clone while another exists creates aliased
// &mut references — undefined behaviour in Rust.
//
// Under Miri this test triggers a Stacked Borrows violation.
// ---------------------------------------------------------------------------
#[actix_rt::test]
async fn waiter_clone_creates_aliased_mut_ref() {
    let mut cond = Condition::new();

    // Allocate a waiter — this inserts token 0 into the shared slab.
    let waiter1 = cond.wait();

    // Poll waiter1 so it stores a LocalWaker in slab[token].
    // Internally: `this.inner.get_mut().data.get_unchecked_mut(this.token)`
    // This creates a &mut reference into the slab through the Cell.
    let mut waiter1 = waiter1;
    let poll_result = lazy(|cx| Pin::new(&mut waiter1).poll(cx)).await;
    assert_eq!(poll_result, Poll::Pending);

    // Clone waiter1. Internally this calls:
    //   `self.inner.get_mut_unsafe().data.insert(None)`
    // get_mut_unsafe() creates another &mut reference to the *same* Inner
    // that waiter1's Cell also points to. This is aliased &mut — UB.
    //
    // If the slab needs to grow, it reallocates its backing Vec,
    // invalidating any pointers derived from the old allocation.
    let waiter2 = waiter1.clone();

    // Poll the clone — accesses the slab again via get_unchecked_mut
    let mut waiter2 = waiter2;
    let poll_result = lazy(|cx| Pin::new(&mut waiter2).poll(cx)).await;
    assert_eq!(poll_result, Poll::Pending);

    // Notify to unblock and clean up
    cond.notify();
    waiter1.await;
    waiter2.await;
}

// ---------------------------------------------------------------------------
// Test 2: Stale-token access after drop + clone
//
// After dropping a Waiter (which removes its token from the slab), cloning
// another waiter may reuse the freed slot. A stale reference to the old
// token slot then accesses reallocated or reassigned memory.
// ---------------------------------------------------------------------------
#[actix_rt::test]
async fn stale_token_after_drop_and_clone() {
    let mut cond = Condition::new();

    // Create several waiters to populate the slab
    let w0 = cond.wait(); // token 0
    let w1 = cond.wait(); // token 1
    let w2 = cond.wait(); // token 2

    // Poll w1 so it has a waker stored in slab[1]
    let mut w1 = w1;
    let _ = lazy(|cx| Pin::new(&mut w1).poll(cx)).await;

    // Drop w0 — removes token 0 from slab. The freed slot may be reused.
    drop(w0);

    // Clone w2 — inserts a new entry. The slab may reuse token 0's slot
    // or grow and reallocate. Either way, the internal mutation via
    // get_mut_unsafe() while w1 and w2 share the same Cell is UB.
    let w3 = w2.clone();

    // Poll w1 again — uses get_unchecked_mut(token=1). If the slab
    // reallocated during the clone, this accesses freed memory.
    let _ = lazy(|cx| Pin::new(&mut w1).poll(cx)).await;

    // Clean up
    cond.notify();
    let mut w2 = w2;
    let mut w3 = w3;
    let _ = lazy(|cx| Pin::new(&mut w2).poll(cx)).await;
    let _ = lazy(|cx| Pin::new(&mut w3).poll(cx)).await;
    // Drop remaining
    drop(w1);
    drop(w2);
    drop(w3);
}

// ---------------------------------------------------------------------------
// Test 3: Force slab reallocation via many clones
//
// By cloning many waiters, we force the internal Slab to grow and
// reallocate its backing storage. Any reference derived from
// get_mut_unsafe() or get_unchecked_mut() before the reallocation
// becomes a dangling pointer.
// ---------------------------------------------------------------------------
#[actix_rt::test]
async fn slab_reallocation_via_mass_clone() {
    let mut cond = Condition::new();
    let w0 = cond.wait();

    // Poll w0 — creates a reference into slab memory
    let mut w0 = w0;
    let _ = lazy(|cx| Pin::new(&mut w0).poll(cx)).await;

    // Clone many times to force slab growth/reallocation.
    // Each clone calls get_mut_unsafe().data.insert(None),
    // potentially reallocating the slab's Vec<Entry>.
    let mut clones = Vec::new();
    for _ in 0..64 {
        clones.push(w0.clone());
    }

    // Poll w0 again — if slab reallocated, this dereferences freed memory
    let _ = lazy(|cx| Pin::new(&mut w0).poll(cx)).await;

    // Clean up
    cond.notify();
    drop(w0);
    for c in clones {
        drop(c);
    }
}
