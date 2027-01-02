//! Non-unix: no alternate stack, no handler, no table. The compiler emits
//! the init call on every target, so it must resolve.

/// `@seq_word_table` row as the compiler emits it.
#[repr(C)]
pub struct WordEntry {
    pub start: *const std::ffi::c_void,
    pub name: *const std::os::raw::c_char,
}

/// # Safety
/// Ignored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn patch_seq_stack_overflow_init(_table: *const WordEntry, _n: usize) {}

/// A coroutine's registration; nothing to register.
pub(crate) struct SlotGuard {
    _private: (),
}

/// No alternate signal stack on this platform.
pub(crate) fn prepare_thread() {}

/// No stack registration on this platform.
pub(crate) fn enter_strand(_id: u64) -> SlotGuard {
    SlotGuard { _private: () }
}
