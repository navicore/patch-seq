//! The stack-overflow `SIGSEGV`/`SIGBUS` handler: classify the fault against
//! the live stacks, report, `_exit`. Async-signal-safe throughout — the
//! faulting thread may hold the allocator lock, so this is `write(2)` and
//! statics only: no thread-locals, no allocation, no locks, no `may` calls.

use std::cell::UnsafeCell;
use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, Ordering};

use super::impl_unix::{LIVE_STACKS, STACK_SIZE, STACK_WORDS, WORDS};
use super::{MAX_NAMES, STACK_OVERFLOW_EXIT, is_overflow, scan_words};
use crate::signal::handlers::install_siginfo_handler;

/// The empty name, as a placeholder for unmatched slots in the names array.
const EMPTY: &CStr = c"";

/// The disposition our handler replaced, per signal: `generator`'s handler,
/// then whatever it saved. A fault that is not a strand overflow is handed
/// back to it. Written once, under the installer's `Once`.
pub(super) static SAVED_SIGSEGV: SavedAction = SavedAction::new();
pub(super) static SAVED_SIGBUS: SavedAction = SavedAction::new();

pub(super) struct SavedAction {
    ready: AtomicBool,
    action: UnsafeCell<MaybeUninit<libc::sigaction>>,
}

// SAFETY: `action` is written once, before `ready` is stored with `Release`;
// it is read only after an `Acquire` load of `ready` observes `true`.
unsafe impl Sync for SavedAction {}

impl SavedAction {
    const fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
            action: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    fn save(&self, action: libc::sigaction) {
        unsafe { (*self.action.get()).write(action) };
        self.ready.store(true, Ordering::Release);
    }

    /// Re-install the disposition we replaced. The faulting instruction
    /// re-executes when the handler returns and the signal is delivered
    /// again — now to the previous handler.
    fn restore(&self, sig: libc::c_int) {
        if self.ready.load(Ordering::Acquire) {
            unsafe {
                libc::sigaction(sig, (*self.action.get()).as_ptr(), std::ptr::null_mut());
            }
        }
    }
}

/// Install our handler for both signals, above `generator`'s. Runs once, on
/// the first strand, from a generator stack — see `overflow.rs`.
pub(super) fn install() {
    for (sig, saved) in [
        (libc::SIGSEGV, &SAVED_SIGSEGV),
        (libc::SIGBUS, &SAVED_SIGBUS),
    ] {
        // On failure our handler is not installed for this signal and
        // `saved` stays disabled: nothing to restore, nothing to call.
        if let Ok(previous) = install_siginfo_handler(sig, overflow_handler, 0) {
            saved.save(previous);
        }
    }
}

/// Overflow iff the stack pointer is on a registered strand stack and the
/// fault lies just below it; otherwise chain. On overflow: report, exit.
pub(super) unsafe extern "C" fn overflow_handler(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    ctx: *mut libc::c_void,
) {
    let (addr, sp) = unsafe { ((*info).si_addr() as usize, stack_pointer(ctx)) };
    let size = STACK_SIZE.load(Ordering::Relaxed);

    // The matching stack closest above `sp` is the one that overflowed: a
    // strand that ran off its bottom also sits below every stack further up,
    // so those match the ran-off rule too.
    let hit = LIVE_STACKS
        .iter()
        .filter(|slot| slot.id.load(Ordering::Acquire) != 0)
        .filter_map(|slot| {
            let top = slot.top.load(Ordering::Acquire);
            is_overflow(sp, addr, top, size).then_some((top, slot))
        })
        .min_by_key(|&(top, _)| top);

    let Some((_, slot)) = hit else {
        match sig {
            libc::SIGSEGV => SAVED_SIGSEGV.restore(sig),
            libc::SIGBUS => SAVED_SIGBUS.restore(sig),
            _ => {}
        }
        return;
    };

    report(
        slot.id.load(Ordering::Acquire),
        sp,
        slot.top.load(Ordering::Acquire),
        size,
    );
    unsafe { libc::_exit(STACK_OVERFLOW_EXIT) };
}

/// Three lines to stderr, built in a fixed buffer:
///
/// ```text
/// seq: stack overflow in strand 1 (1048576 of 1048576 bytes used, SEQ_STACK_SIZE=131072)
/// seq: ~65482 non-tail frames, deepest: countdown countdown countdown
/// seq: make the recursion tail-recursive, or raise SEQ_STACK_SIZE
/// ```
fn report(id: u64, sp: usize, top: usize, size: usize) {
    let mut out = Report::new();
    let used = top.saturating_sub(sp).min(size);
    out.bytes(b"seq: stack overflow in strand ");
    out.uint(id as usize);
    out.bytes(b" (");
    out.uint(used);
    out.bytes(b" of ");
    out.uint(size);
    out.bytes(b" bytes used, SEQ_STACK_SIZE=");
    out.uint(STACK_WORDS.load(Ordering::Relaxed));
    out.bytes(b")\n");

    let mut names = [EMPTY; MAX_NAMES];
    let frames = WORDS.get().map_or(0, |table| {
        // Never read below the stack's bottom: that is the guard page (or
        // whatever a large frame stepped into), and reading it would fault
        // inside the handler.
        let start = sp.max(top.saturating_sub(size));
        let start = (start + 7) & !7;
        if start >= top {
            return 0;
        }
        // All of [bottom, top) is the strand's mapped stack; never below.
        let stack = unsafe { std::slice::from_raw_parts(start as *const usize, (top - start) / 8) };
        scan_words(table, stack, &mut names)
    });
    if frames == 0 {
        out.bytes(b"seq: no Seq frames identified on the stack\n");
    } else {
        out.bytes(b"seq: ~");
        out.uint(frames);
        out.bytes(b" non-tail frames, deepest:");
        for name in names.iter().take(frames.min(MAX_NAMES)) {
            out.bytes(b" ");
            out.bytes(name.to_bytes());
        }
        out.bytes(b"\n");
    }
    out.bytes(b"seq: make the recursion tail-recursive, or raise SEQ_STACK_SIZE\n");
    out.flush();
}

/// Fixed-size output buffer flushed with `libc::write`.
struct Report {
    buf: [u8; 1024],
    len: usize,
}

impl Report {
    fn new() -> Self {
        Self {
            buf: [0; 1024],
            len: 0,
        }
    }

    fn bytes(&mut self, s: &[u8]) {
        for &b in s {
            if self.len == self.buf.len() {
                self.flush();
            }
            self.buf[self.len] = b;
            self.len += 1;
        }
    }

    fn uint(&mut self, mut v: usize) {
        let mut tmp = [0u8; 20];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        self.bytes(&tmp[i..]);
    }

    fn flush(&mut self) {
        unsafe {
            libc::write(libc::STDERR_FILENO, self.buf.as_ptr().cast(), self.len);
        }
        self.len = 0;
    }
}

/// The faulting thread's stack pointer, from the signal context. Without a
/// known layout, return a value no slot can match so the fault is chained.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe fn stack_pointer(ctx: *mut libc::c_void) -> usize {
    unsafe { (*(ctx as *mut libc::ucontext_t)).uc_mcontext.gregs[libc::REG_RSP as usize] as usize }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
unsafe fn stack_pointer(ctx: *mut libc::c_void) -> usize {
    unsafe { (*(ctx as *mut libc::ucontext_t)).uc_mcontext.sp as usize }
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
unsafe fn stack_pointer(ctx: *mut libc::c_void) -> usize {
    unsafe { (*(ctx as *mut libc::ucontext_t)).uc_mcontext.__ss.__rsp as usize }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
unsafe fn stack_pointer(ctx: *mut libc::c_void) -> usize {
    unsafe { (*(ctx as *mut libc::ucontext_t)).uc_mcontext.__ss.__sp as usize }
}

#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "aarch64"),
    all(target_os = "macos", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64"),
)))]
unsafe fn stack_pointer(_ctx: *mut libc::c_void) -> usize {
    usize::MAX
}
