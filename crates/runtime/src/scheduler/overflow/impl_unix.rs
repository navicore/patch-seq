//! Unix implementation of stack-overflow safety: the word table, the
//! live-stack table, the per-thread alternate signal stack, and strand
//! registration. The signal handler itself is in `handler.rs`.

use std::cell::Cell;
use std::ffi::CStr;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::handler;

/// Concurrent strands that can be diagnosed. Beyond this a strand runs
/// untracked and overflows as it did before this module existed.
const MAX_LIVE_STACKS: usize = 4096;

/// Alternate signal stack per OS thread. Generous: glibc's `SIGSTKSZ` grows
/// with the xsave area, and the handler's report buffer lives here too.
const ALT_STACK_SIZE: usize = 64 * 1024;

/// `@seq_word_table` row as the compiler emits it.
#[repr(C)]
pub struct WordEntry {
    pub start: *const std::ffi::c_void,
    pub name: *const std::os::raw::c_char,
}

/// The rows sorted by start; `OnceLock` reads are plain atomic loads, which
/// is all the handler may do.
pub(super) static WORDS: OnceLock<Vec<(usize, &'static CStr)>> = OnceLock::new();

/// Usable bytes of every Seq coroutine stack. `SEQ_STACK_SIZE` is passed to
/// `may` unchanged, and `may`/`generator` take it in **words** (`generator`'s
/// `Stack::new`: "`size * size_of::<usize>()` bytes"), so the documented
/// "128 KB" default is a 1 MiB mapping. This is the real size.
pub(super) static STACK_SIZE: AtomicUsize = AtomicUsize::new(0);

/// `SEQ_STACK_SIZE` as configured (words) — what the diagnostic tells the
/// user to raise, in the unit the variable uses.
pub(super) static STACK_WORDS: AtomicUsize = AtomicUsize::new(0);

/// Hand the compiler's `@seq_word_table` to the runtime: sort it by address
/// (emission order is not address order) and record the coroutine stack size
/// (see [`STACK_SIZE`]).
///
/// # Safety
/// `table` must point to `n` valid rows whose `name`s point to NUL-terminated
/// strings that live for the program's lifetime — the compiler emits them as
/// module constants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn patch_seq_stack_overflow_init(table: *const WordEntry, n: usize) {
    let words = may::config().get_stack_size();
    STACK_WORDS.store(words, Ordering::Relaxed);
    STACK_SIZE.store(words * std::mem::size_of::<usize>(), Ordering::Relaxed);
    let mut words: Vec<(usize, &'static CStr)> = (0..n)
        .map(|i| unsafe {
            let row = &*table.add(i);
            (row.start as usize, CStr::from_ptr(row.name))
        })
        .collect();
    words.sort_unstable_by_key(|&(start, _)| start);
    words.dedup_by(|a, b| a.0 == b.0);
    let _ = WORDS.set(words);
}

/// One live strand stack. `id != 0` means live. `top` is written only after
/// the claim, so readers load `id` (Acquire) first and `top` (Acquire) after.
pub(super) struct StackSlot {
    pub(super) id: AtomicU64,
    pub(super) top: AtomicUsize,
}

impl StackSlot {
    const fn new() -> Self {
        Self {
            id: AtomicU64::new(0),
            top: AtomicUsize::new(0),
        }
    }
}

pub(super) static LIVE_STACKS: [StackSlot; MAX_LIVE_STACKS] =
    [const { StackSlot::new() }; MAX_LIVE_STACKS];

/// Where the next free-slot scan starts, so claims spread over the table.
static CURSOR: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Set once this thread has an alternate signal stack.
    static ALT_STACK_READY: Cell<bool> = const { Cell::new(false) };
}

/// Give the calling OS thread an alternate signal stack, once. Safe to call
/// anywhere; a thread must have one before any user code runs on it, because
/// the overflow handler runs with `SA_ONSTACK` and the thread's own stack may
/// be the one that overflowed.
pub(crate) fn prepare_thread() {
    if ALT_STACK_READY.with(|ready| ready.replace(true)) {
        return;
    }
    let buffer: &'static mut [u8] = Box::leak(vec![0u8; ALT_STACK_SIZE].into_boxed_slice());
    let stack = libc::stack_t {
        ss_sp: buffer.as_mut_ptr().cast(),
        ss_size: buffer.len(),
        ss_flags: 0,
    };
    // On failure the thread simply has no alt stack: an overflow there then
    // dies by signal as it did before this module. Nothing sensible to do.
    unsafe {
        libc::sigaltstack(&stack, std::ptr::null_mut());
    }
}

static HANDLER: Once = Once::new();

/// A coroutine's registration in the live-stack table; releases it on drop.
pub(crate) struct SlotGuard {
    index: Option<usize>,
}

/// The first thing every user-code coroutine closure does (strand and
/// weave alike): install the overflow handler (first strand only), make sure
/// this thread has an alternate signal stack, and register the coroutine's
/// stack. Cheap — a `Once`, a thread-local check, one CAS scan.
pub(crate) fn enter_strand(id: u64) -> SlotGuard {
    HANDLER.call_once(handler::install);
    prepare_thread();
    let marker = 0u8;
    // This frame's address rounded up to a page: Seq frames lie below it,
    // the generator's bookkeeping at the very top of the mapping above it.
    let page = page_size();
    let top = (std::hint::black_box(&marker) as *const u8 as usize + page - 1) & !(page - 1);
    SlotGuard {
        index: claim_slot(id, top),
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Some(i) = self.index {
            LIVE_STACKS[i].id.store(0, Ordering::Release);
        }
    }
}

fn page_size() -> usize {
    static PAGE: OnceLock<usize> = OnceLock::new();
    *PAGE.get_or_init(|| unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize })
}

/// Claim a free slot for strand `id`. The scan starts at a rotating cursor
/// so claims spread across the table; `top` is stored only after the claim
/// so a losing racer's `top` never lands on the winner's slot.
fn claim_slot(id: u64, top: usize) -> Option<usize> {
    let start = CURSOR.fetch_add(1, Ordering::Relaxed) % MAX_LIVE_STACKS;
    (0..MAX_LIVE_STACKS)
        .map(|k| (start + k) % MAX_LIVE_STACKS)
        .find(|&i| {
            let slot = &LIVE_STACKS[i];
            if slot.id.load(Ordering::Relaxed) != 0
                || slot
                    .id
                    .compare_exchange(0, id, Ordering::AcqRel, Ordering::Relaxed)
                    .is_err()
            {
                return false;
            }
            slot.top.store(top, Ordering::Release);
            true
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_and_release_a_slot() {
        let guard = enter_strand(42);
        let i = guard.index.expect("table is empty, a slot must be free");
        assert_eq!(LIVE_STACKS[i].id.load(Ordering::Acquire), 42);
        assert!(LIVE_STACKS[i].top.load(Ordering::Acquire) > 0);
        drop(guard);
        assert_eq!(LIVE_STACKS[i].id.load(Ordering::Acquire), 0);
    }

    #[test]
    fn live_stacks_is_a_plain_static_table() {
        // The handler indexes it without any synchronisation of its own.
        assert_eq!(LIVE_STACKS.len(), MAX_LIVE_STACKS);
    }
}
