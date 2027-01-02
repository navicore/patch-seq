//! Pure-helper tests: table lookup, stack scan, overflow classification.
//! The handler itself is exercised end to end by
//! `crates/compiler/tests/stack_overflow.rs`.

use super::*;
use std::ffi::CString;

const EMPTY: &CStr = c"";

/// A sorted table as `patch_seq_stack_overflow_init` would build it.
fn table(rows: &[(usize, &str)]) -> Vec<(usize, &'static CStr)> {
    let mut v: Vec<(usize, &'static CStr)> =
        rows.iter().map(|&(start, name)| (start, c(name))).collect();
    v.sort_by_key(|row| row.0);
    v
}

fn c(name: &str) -> &'static CStr {
    Box::leak(CString::new(name).unwrap().into_boxed_c_str())
}

#[test]
fn lookup_matches_the_row_below_and_stops_at_the_sentinel() {
    // 300 is the sentinel row: everything from there up is runtime code.
    let t = table(&[(100, "a"), (200, "b"), (300, "")]);
    assert_eq!(lookup_in(&t, 100), Some(c("a")));
    assert_eq!(lookup_in(&t, 199), Some(c("a"))); // return address just before b
    assert_eq!(lookup_in(&t, 200), Some(c("b")));
    assert_eq!(lookup_in(&t, 299), Some(c("b")));
    assert_eq!(lookup_in(&t, 300), None); // sentinel
    assert_eq!(lookup_in(&t, 999_999), None); // runtime text above every word
    assert_eq!(lookup_in(&t, 99), None); // below the first word
    assert_eq!(lookup_in(&[], 100), None);
}

#[test]
fn scan_counts_return_addresses_deepest_first() {
    let t = table(&[(100, "a"), (200, "b"), (300, "")]);
    // Values as they'd be read from sp upward: return addresses into a and b
    // interleaved with data, a stale sentinel address, and garbage.
    let stack = [
        777,     // data
        100 + 5, // into a
        0,       // data
        200 + 1, // into b
        200 + 2, // into b
        300,     // sentinel: runtime, not a word
        100,     // into a
    ];
    let mut names = [EMPTY; MAX_NAMES];
    assert_eq!(scan_words(&t, &stack, &mut names), 4);
    assert_eq!(names[..4], [c("a"), c("b"), c("b"), c("a")]);
    assert_eq!(names[4], EMPTY); // untouched beyond the matches
}

#[test]
fn scan_keeps_the_first_max_names_and_counts_the_rest() {
    let t = table(&[(100, "loop"), (200, "")]);
    let stack: Vec<usize> = (0..20).map(|_| 100).collect();
    let mut names = [EMPTY; MAX_NAMES];
    assert_eq!(scan_words(&t, &stack, &mut names), 20);
    assert!(names.iter().all(|n| *n == c("loop")));
}

#[test]
fn is_overflow_requires_running_on_the_stack_and_faulting_just_below_it() {
    let size = 0x20_000;
    let top = 0x10_0000;
    let bottom = top - size;

    // The `call` whose return-address push lands on the guard page.
    assert!(is_overflow(bottom + 0x100, bottom - 8, top, size));
    // A frame that stepped over the guard page, within the slack window.
    assert!(is_overflow(bottom - 0x1000, bottom - 0x2000, top, size));
    assert!(is_overflow(bottom, bottom - SLACK, top, size));

    // Wild pointer from a frame well inside the stack: a bug, not overflow.
    assert!(!is_overflow(bottom + 0x100, 0x42_4242, top, size));
    // An address inside the stack cannot be an overflow fault — it is mapped.
    assert!(!is_overflow(bottom + 0x100, bottom + 0x50, top, size));
    // Fault while running on some other stack (main thread, scheduler).
    assert!(!is_overflow(top + 0x5_0000, bottom - 8, top, size));
    // Beyond the slack window above, or a fault far below while running on
    // the stack.
    assert!(!is_overflow(top + SLACK, bottom - 8, top, size));
    assert!(!is_overflow(bottom + 0x100, bottom - SLACK - 1, top, size));
    // Just below the window with the fault far from `sp`: neither rule
    // (a ran-off stack faults *at* its stack pointer).
    assert!(!is_overflow(bottom - SLACK - 1, bottom + 0x50, top, size));
    assert!(!is_overflow(bottom - SLACK - 1, 0x42_4242, top, size));
}

#[test]
fn is_overflow_recognizes_a_stack_that_ran_past_its_bottom() {
    // A runtime frame larger than a page stepped over the guard page and the
    // recursion continued through the mappings below (observed: 1 MiB, eight
    // pool stacks) until it hit another guard page right at the new `sp`.
    let size = 0x2_0000;
    let top = 0x100_0000;
    let bottom = top - size;
    let sp = bottom - 0x10_0000;
    assert!(is_overflow(sp, sp - 8, top, size)); // the call that finally faulted
    assert!(is_overflow(sp, sp + 0x40, top, size)); // a local in the frame

    // A wild pointer far from `sp` while running off the end: not a stack
    // access, not ours.
    assert!(!is_overflow(sp, 0x42_4242, top, size));
    assert!(!is_overflow(sp, sp + SLACK, top, size));
}

#[test]
fn is_overflow_tolerates_a_tiny_or_unset_stack_size() {
    // STACK_SIZE is 0 before init: nothing may match, nothing may panic.
    assert!(!is_overflow(0x1000, 0x8, 0x2000, 0));
    assert!(!is_overflow(usize::MAX, usize::MAX, usize::MAX, usize::MAX));
}
