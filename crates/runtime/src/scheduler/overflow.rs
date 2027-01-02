//! Stack-overflow safety (issue #642, docs/design/done/STACK_OVERFLOW.md).
//!
//! `may`'s coroutine stacks end in a `PROT_NONE` guard page and `generator`
//! installs a `SIGSEGV`/`SIGBUS` handler for it — but in a Seq binary that
//! handler never gets to run (`main` is LLVM-generated, so Rust's
//! `std::rt::init` never installs the alternate signal stack its `SA_ONSTACK`
//! relies on), and when it does run it yields out of the generator, abandoning
//! the strand before `ACTIVE_STRANDS` is decremented, so `scheduler_run`
//! waits forever. This module owns the failure instead:
//!
//! - [`prepare_thread`] gives each OS thread that runs user code a 64 KiB
//!   alternate signal stack.
//! - [`enter_strand`], the first thing every user-code coroutine closure
//!   does, installs our handler *above* `generator`'s (we are then on a
//!   generator stack, so `generator`'s `init_once` has already run) and
//!   registers the coroutine's stack in a global lock-free table.
//! - the handler classifies the fault against that table, prints a
//!   diagnostic naming the deepest words, and `_exit`s with
//!   [`STACK_OVERFLOW_EXIT`]. It never yields and never returns from an
//!   overflow, so the scheduler's bookkeeping cannot hang. Any fault that is
//!   not a strand-stack overflow is handed back to the previous disposition.
//!
//! The handler touches statics only: no thread-locals, no `may`/`generator`
//! context queries (those allocate the root context on a thread that never
//! ran a coroutine), no allocation, no locks.
//!
//! Non-unix targets get no-op stubs, like `signal/`.

use std::ffi::CStr;

/// Exit status of a process killed by a strand stack overflow (`EX_SOFTWARE`),
/// distinct from program exit codes and from death by signal.
pub const STACK_OVERFLOW_EXIT: i32 = 70;

/// A strand's stack is `[top - size, top)`; a fault whose address lies in this
/// window *below* it is still an overflow of that stack. Covers runtime
/// frames larger than a page, which the compiler's stack probes do not.
pub(crate) const SLACK: usize = 64 * 1024;

/// Word names printed for the deepest frames.
pub(crate) const MAX_NAMES: usize = 8;

/// The word whose text contains `addr`, if any, in `table` — `(function
/// start, name)` rows sorted by start. A row covers everything from its start
/// up to the next row's start, so the sentinel row (empty name) is what
/// keeps runtime addresses above the last Seq function from being attributed
/// to that word.
pub(crate) fn lookup_in(table: &[(usize, &'static CStr)], addr: usize) -> Option<&'static CStr> {
    let idx = table
        .partition_point(|&(start, _)| start <= addr)
        .checked_sub(1)?;
    let name = table[idx].1;
    (!name.is_empty()).then_some(name)
}

/// Count the return addresses into Seq words found in `stack` — the
/// overflowed strand's stack from `sp` upward, as words — and write the first
/// [`MAX_NAMES`], deepest first, into `names`. Every live frame's return
/// address sits on the stack, and a Seq frame's points into its caller, so
/// the count is the non-tail recursion depth. Approximate by design.
pub(crate) fn scan_words(
    table: &[(usize, &'static CStr)],
    stack: &[usize],
    names: &mut [&'static CStr; MAX_NAMES],
) -> usize {
    let mut count = 0;
    for &value in stack {
        if let Some(name) = lookup_in(table, value) {
            count += 1;
            if count <= MAX_NAMES {
                names[count - 1] = name;
            }
        }
    }
    count
}

/// Whether a fault at `addr` with the stack pointer at `sp`, on a strand
/// whose stack tops out at `top` with `size` bytes, is that strand
/// overflowing. Two shapes:
///
/// - **Guard hit**: running on the stack, faulting just below it — the
///   `call` or `push` that reached the guard page. The common case.
/// - **Ran off**: the stack pointer is *below* the strand's own bottom and
///   the fault is a stack access right there. A runtime frame larger than a
///   page stepped over the guard page (`generator`'s is one page; the
///   compiler's probes cover Seq code, not the Rust runtime), and the
///   recursion kept going through whatever is mapped below until it hit
///   another guard. Distance is unbounded, so this rule has none.
///
/// A wild pointer from a frame well inside the stack qualifies under
/// neither; nor does a fault on the main thread or between coroutines.
pub(crate) fn is_overflow(sp: usize, addr: usize, top: usize, size: usize) -> bool {
    // Before init the size is unknown; nothing may match.
    if size == 0 {
        return false;
    }
    let bottom = top.saturating_sub(size);
    let on_stack = sp >= bottom.saturating_sub(SLACK) && sp < top.saturating_add(SLACK);
    let just_below = addr >= bottom.saturating_sub(SLACK) && addr < bottom;
    let ran_off = sp < bottom.saturating_sub(SLACK);
    let at_sp = addr >= sp.saturating_sub(SLACK) && addr < sp.saturating_add(SLACK);
    (on_stack && just_below) || (ran_off && at_sp)
}

#[cfg(unix)]
mod impl_unix;
#[cfg(unix)]
pub use impl_unix::{WordEntry, patch_seq_stack_overflow_init};
#[cfg(unix)]
pub(crate) use impl_unix::{enter_strand, prepare_thread};

#[cfg(unix)]
mod handler;

#[cfg(not(unix))]
mod impl_stub;
#[cfg(not(unix))]
pub use impl_stub::{WordEntry, patch_seq_stack_overflow_init};
#[cfg(not(unix))]
pub(crate) use impl_stub::{enter_strand, prepare_thread};

#[cfg(test)]
mod tests;
