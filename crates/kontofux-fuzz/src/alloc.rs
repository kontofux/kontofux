/* alloc.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A global allocator that remembers the largest single allocation per
//! thread, so a campaign can tell when a parser allocates according to a
//! length field instead of according to the data it actually has, and how
//! much a thread holds at most ([`TrackingAllocator::held_peak`]), so a test
//! can bound what decoding a message takes in all.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    // Const-initialised and without a destructor: using it from inside the
    // allocator never allocates or registers anything.
    static PEAK: Cell<usize> = const { Cell::new(0) };
    // Bytes allocated minus bytes freed by this thread, and the highest
    // value since the last `reset_held_peak`. Signed: a thread may free
    // what another allocated.
    static HELD: Cell<i64> = const { Cell::new(0) };
    static HELD_PEAK: Cell<i64> = const { Cell::new(0) };
    static HELD_BASE: Cell<i64> = const { Cell::new(0) };
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The system allocator, recording the largest allocation per thread.
///
/// Install it in a test binary with
/// `#[global_allocator] static ALLOCATOR: TrackingAllocator = TrackingAllocator;`.
pub struct TrackingAllocator;

impl TrackingAllocator {
    /// Whether this is the process's global allocator (it has allocated).
    pub fn is_active() -> bool {
        ACTIVE.load(Ordering::Relaxed)
    }

    /// Forgets the current thread's largest allocation.
    pub fn reset_peak() {
        let _ = PEAK.try_with(|peak| peak.set(0));
    }

    /// The current thread's largest allocation since the last reset.
    pub fn peak() -> usize {
        PEAK.try_with(Cell::get).unwrap_or(0)
    }

    /// Starts measuring what the current thread holds from now on.
    pub fn reset_held_peak() {
        let held = HELD.try_with(Cell::get).unwrap_or(0);
        let _ = HELD_BASE.try_with(|base| base.set(held));
        let _ = HELD_PEAK.try_with(|peak| peak.set(held));
    }

    /// The most the current thread held at once since
    /// [`Self::reset_held_peak`], beyond what it held then.
    pub fn held_peak() -> usize {
        let peak = HELD_PEAK.try_with(Cell::get).unwrap_or(0);
        let base = HELD_BASE.try_with(Cell::get).unwrap_or(0);
        usize::try_from(peak - base).unwrap_or(0)
    }

    fn record(size: usize) {
        if !ACTIVE.load(Ordering::Relaxed) {
            ACTIVE.store(true, Ordering::Relaxed);
        }
        let _ = PEAK.try_with(|peak| {
            if size > peak.get() {
                peak.set(size);
            }
        });
    }

    /// Records that the current thread now holds `delta` bytes more (or
    /// less).
    fn hold(delta: i64) {
        let _ = HELD.try_with(|held| {
            let now = held.get() + delta;
            held.set(now);
            let _ = HELD_PEAK.try_with(|peak| {
                if now > peak.get() {
                    peak.set(now);
                }
            });
        });
    }

    fn signed(size: usize) -> i64 {
        i64::try_from(size).unwrap_or(i64::MAX)
    }
}

// SAFETY: every call is forwarded unchanged to the system allocator; the
// bookkeeping only touches thread-local `Cell`s and an atomic flag, none of
// which allocates.
unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Self::record(layout.size());
        Self::hold(Self::signed(layout.size()));
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Self::record(layout.size());
        Self::hold(Self::signed(layout.size()));
        // SAFETY: as for `alloc`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        Self::hold(-Self::signed(layout.size()));
        // SAFETY: as for `alloc`; `ptr` came from `System` via this type.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        Self::record(new_size);
        Self::hold(Self::signed(new_size) - Self::signed(layout.size()));
        // SAFETY: as for `dealloc`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
