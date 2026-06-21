//! Custom cell impl

use std::cell::UnsafeCell;
use std::fmt;
use std::rc::Rc;

pub(crate) struct Cell<T> {
    pub(crate) inner: Rc<UnsafeCell<T>>,
}

impl<T> Clone for Cell<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for Cell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

impl<T> Cell<T> {
    pub(crate) fn new(inner: T) -> Self {
        Self {
            inner: Rc::new(UnsafeCell::new(inner)),
        }
    }

    pub(crate) fn strong_count(&self) -> usize {
        Rc::strong_count(&self.inner)
    }

    pub(crate) fn get_ref(&self) -> &T {
        unsafe { &*self.inner.as_ref().get() }
    }

    pub(crate) fn get_mut(&mut self) -> &mut T {
        unsafe { &mut *self.inner.as_ref().get() }
    }

    #[allow(clippy::mut_from_ref)]
    pub(crate) unsafe fn get_mut_unsafe(&self) -> &mut T {
        &mut *self.inner.as_ref().get()
    }
}

// ---------------------------------------------------------------------------
// Reproduction for GHSA-hhw2-pqhf-vmx2 — Cell unsoundness
//
// Run with Miri to detect UB:
//   cargo +nightly miri test -p actix-utils cell::tests
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    /// Cell::get_mut_unsafe takes &self but returns &mut T.
    /// Two clones of Cell share the same Rc<UnsafeCell<T>>, so calling
    /// get_mut_unsafe on both simultaneously creates two &mut references
    /// to the same memory — immediate UB (aliased mutable references).
    ///
    /// Miri reports: "Undefined Behavior: not granting access to tag …"
    #[test]
    fn aliased_mut_refs_via_get_mut_unsafe() {
        let cell1: Cell<Vec<u8>> = Cell::new(vec![1, 2, 3]);
        let cell2 = cell1.clone(); // same Rc, same UnsafeCell

        unsafe {
            let r1: &mut Vec<u8> = cell1.get_mut_unsafe();
            let r2: &mut Vec<u8> = cell2.get_mut_unsafe();
            // r1 and r2 are both &mut to the same Vec — UB.
            r1.push(4);
            r2.push(5);
            // Under Miri this is caught as a Stacked Borrows violation.
            assert!(r1.len() >= 4);
        }
    }

    /// get_mut takes &mut self, but since Cell is Clone (via Rc),
    /// you can have one &mut Cell and another &Cell simultaneously
    /// (through different bindings). get_mut + get_ref on clones
    /// creates &mut T + &T aliases — also UB.
    #[test]
    fn get_mut_aliases_with_get_ref() {
        let cell1: Cell<Vec<u8>> = Cell::new(vec![10, 20]);
        let cell2 = cell1.clone();

        let shared_ref: &Vec<u8> = cell2.get_ref();
        let saved_len = shared_ref.len();

        let mut cell1 = cell1;
        let exclusive_ref: &mut Vec<u8> = cell1.get_mut();
        // exclusive_ref and shared_ref alias the same Vec — UB.
        exclusive_ref.push(30);

        // The shared_ref now observes a mutated value, violating
        // the immutability guarantee of &T.
        assert!(shared_ref.len() > saved_len);
    }
}
