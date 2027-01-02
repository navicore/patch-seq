# Stack Overflow Safety

> Status: **implemented** (2027-01-01), x86_64-linux. Checkpoints 1–3 and
> 5–7 verified locally; 4 (seq-lisp's own reproducer) and 8 (aarch64) await
> their owners. Resolves #642 and the Tier 2 "stack overflow corrupts the
> heap" gap in [LANGUAGE_GAPS](../LANGUAGE_GAPS.md). Decisions 1–5 below were
> taken with navicore on 2027-01-01 and are not open questions.
>
> Two facts learned while implementing changed the doc: the default strand
> stack is **1 MiB, not 128 KiB** (`SEQ_STACK_SIZE` reaches `generator` in
> machine words — see Evidence), and the classifier gained a second shape
> for a stack that ran *past* its guard page.

## Intent

Exhausting a strand's stack must end the process with a diagnostic and a
non-zero exit — never a core dump, never a corrupted heap, never a hang —
and must cost nothing for programs that do not overflow. seq-lisp, whose
only iteration is recursion, hits this at ~1500 non-tail frames and at
~2500 levels of source nesting.

## Evidence (seqc 7.9.0, clang 18.1.3, x86_64-linux, 2027-01-01)

Reproducer (the `string` round-trip stops LLVM from accumulator-loop-ifying
the recursion at `-O3`; without it `-O3` runs 100 000 frames in constant
stack and the bug vanishes):

```seq
: countdown ( Int -- Int )
  dup 0 i.= [ ] [ 1 i.- countdown int->string string->int drop 1 i.+ ] if ;
: main ( -- Int ) 100000 countdown int->string io.write-line 0 ;
```

| build | result |
|---|---|
| `-O3` | exit 139, core dumped, **no message** |
| `-O0` | exit 139, core dumped, **no message** |
| `-O3`, `SEQ_STACK_SIZE=8M` | `100000`, exit 0 |
| `-O3`, after this change | exit **70**: `seq: stack overflow in strand 1 (1048576 of 1048576 bytes used, SEQ_STACK_SIZE=131072)` / `seq: ~65482 non-tail frames, deepest: countdown countdown …` |
| `-O0`, after this change | exit **70**, ~21830 frames, same shape |

A correction to the project's own documentation, found while implementing:
`SEQ_STACK_SIZE` is documented as bytes, but `may` passes it to `generator`
unchanged and `generator`'s `Stack::new` takes it in **`usize` words**
("`size * size_of::<usize>()` bytes"). The default 131072 is therefore a
**1 MiB** stack; the runtime now reports the real byte size and the
configured value side by side. The unit was left as is (decision 5) and the
first-class docs were corrected.

`strace -f` on either failing build shows two signals:

```
--- SIGSEGV {si_code=SEGV_ACCERR, si_addr=0x7fcbe08feff8}   ← call's return-address push lands on generator's PROT_NONE guard page
--- SIGSEGV {si_code=SI_KERNEL, si_addr=NULL}                ← kernel could not push the handler's frame: no sigaltstack
killed by SIGSEGV (core dumped)
```

`sigaltstack` calls in the whole run: **0**. `main` is LLVM-generated, so
Rust's `std::rt::init` — which installs an alternate signal stack per
thread in ordinary binaries — never runs. `may` delegates stacks to the
`generator` crate, whose handler is installed with `SA_ONSTACK` but has no
alternate stack to run on; for every small-frame overflow the signal frame
is pushed into the guard page and the kernel kills the process.

A control confirms the mechanism: the same overflow in a plain Rust + `may`
program (`strace`: 36 `sigaltstack` calls) prints `coroutine has overflowed
its stack` and surfaces as a `JoinError` — exit 101, no core dump.

Four symptoms, one causal chain:

1. **No alternate signal stack** → handler cannot run → silent `SIGSEGV`.
   The whole `-O0`/`-O3` result above.
2. **One guard page, no stack probes** (neither clang nor rustc emits
   them on this target) → a frame larger than a page `sub rsp`s *past* the
   guard and writes into the adjacent mapping: another strand's stack (the
   pool's unused ones are mapped next to each other), the Seq value stack,
   or glibc's heap. seq-lisp's `double free or corruption`, the
   `variant_ops/access.rs` panic, and `SIGSEGV outside the coroutine stack`
   (address below the guard, so `generator` classifies it as "not an
   overflow"). After linking at `-O3`, no function in the base or full
   runtime has a frame over a page (checkpoint 6), so in release builds this
   is Seq's own large words — which the probes now cover; the classifier
   keeps a shape for it regardless.
3. **When the handler does run**, it yields out of the generator, abandoning
   the strand closure before `ACTIVE_STRANDS` is decremented; `scheduler_run`
   then waits forever. seq-lisp 7.8.0's "printed the message, then hung".
4. **Diagnostics**: no word, strand, or depth; the message is `generator`'s.

Probe attribute, verified on the reproducer's IR: `"probe-stack"="inline-asm"`
on a `define tailcc` compiles cleanly (it must precede `!dbg`); `seq_countdown`
machine code is **byte-identical** with and without it; a function with an
8 KB frame changes from `sub $0x2008,%rsp` to
`sub $0x1000,%rsp; movq $0,(%rsp); sub $0x1000,%rsp; movq $0,(%rsp)`.

## Constraints

- Zero overhead for valid programs. A diagnostic feature may not slow down
  the code it diagnoses.
- No fork of `may`/`generator`; everything lives in `seq-compiler` and
  `seq-runtime`. (Widening `generator`'s one-page guard upstream is a
  possible follow-up, not part of this.)
- `SEQ_STACK_SIZE` stays 128 KB. The spawn-time trade is recorded in
  `scheduler/lifecycle.rs`; changing it is a separate decision.
- The handler runs with the allocator lock possibly held: `write(2)` and
  `_exit` only — no allocation, no locks, no `eprintln!`.
- Faults that are *not* strand-stack overflows keep today's behaviour:
  chain to the previously installed handler.
- Dead user words are retained today (`seq_unused_word` from a never-called
  word is in the binary: the program's `.text` is one section, so
  `--gc-sections` never splits it). The word table therefore changes no
  dead-code behaviour; it costs 16 bytes plus the name per word
  (~30 KB for seq-lisp's 800 words).

## Decisions (taken, not open)

1. **Scope: clean fatal error.** "Trappable" needs a strand-failure
   channel (`strand.join` / error channel) that does not exist —
   `scheduler.rs` notes it as future work. Follow-up issue, not #642.
2. **Diagnostics: minimal + stack scan.** No frame-pointer walk
   (`"frame-pointer"="all"` costs a push/pop per call).
3. **Exit code 70** (`EX_SOFTWARE`), distinct from the usual 0/1 program
   exits and from signal deaths (139).
4. **No dependency changes.**
5. **`SEQ_STACK_SIZE` unchanged.**

## Approach

1. **Alternate signal stack on every thread that runs user code.**
   `seq-runtime` installs a 64 KB `sigaltstack` per OS thread (leaked
   buffer, thread-local "done" flag) the first time a strand or weave
   closure starts on it, and on the main thread in `scheduler_init`.
2. **Seq's own `SIGSEGV`/`SIGBUS` handler**, installed *after*
   `generator`'s (which `init_once`s during the first coroutine creation,
   i.e. before the first strand closure runs). On a fault it classifies,
   reports, and `_exit(70)`s — it never yields, so the scheduler's
   bookkeeping is irrelevant. Not an overflow → restore the saved
   disposition and return; the re-delivered fault follows `generator`'s
   handler as today.
3. **Stack probes** on every Seq-emitted function via the LLVM attribute
   `"probe-stack"="inline-asm"`. Probes are emitted only for frames
   larger than a page, so sub-page code is unchanged (verified above).
4. **Word table + stack scan** for the diagnostic: codegen emits
   `{ function start, name }` for every Seq-emitted function, closed by a
   sentinel row (`@seq_word_table_end`, emitted last, so the
   highest-addressed Seq function); the handler walks the abandoned stack
   from `sp` upward, treats any 8-byte value that lands inside a word as a
   return address, counts frames and names the deepest ones. Names are the
   source-level ones (`countdown`, not `seq_countdown`). Approximate,
   allocation-free, zero runtime cost.
5. **The handler touches no `may`/`generator` or thread-local state.**
   Every context query there (`is_coroutine()`, `LocalKey::with`) ends in
   `ContextStack::current()`, which allocates the root context on a thread
   that never ran a coroutine — the main thread, for one. Live strand
   stacks are kept in a global lock-free slot table instead.

## Structure

### Compiler — `crates/compiler/src/codegen/`

- **`program.rs`** — `emit_word_table(&self, ir)` runs unconditionally
  (today name strings exist only under `--instrument`). One name string
  per word, shared with `--instrument`'s counter table.
  ```llvm
  @seq_word_name_0 = private constant [14 x i8] c"seq_countdown\00"
  @seq_word_table  = private constant [N x { ptr, ptr }] [
    { ptr, ptr } { ptr @seq_countdown, ptr @seq_word_name_0 }, … ]   ; source order
  ```
  Covers every `define` emitted for Seq code: words, their `_impl`
  variants, `seq_main`, quotation/closure trampolines.
- **`words.rs`, `statements.rs`** — every `define` gains
  `"probe-stack"="inline-asm"` immediately after the parameter list
  (before `!dbg`). One `const SEQ_FN_ATTRS: &str`.
- **`statements.rs::codegen_main_scheduled`** — one new call after
  `patch_seq_scheduler_init`, which also keeps the table through
  `--gc-sections`; the count is the number of rows **sentinel included**:
  `call void @patch_seq_stack_overflow_init(ptr @seq_word_table, i64 N+1)`.
  `codegen_main_pure_inline` is unchanged (see *Not covered*).
- **`runtime/misc.rs`** — `declare void @patch_seq_stack_overflow_init(ptr, i64)`.

### Runtime — `crates/runtime/src/scheduler/overflow.rs` (new, unix; stub elsewhere)

```rust
#[repr(C)] pub struct WordEntry { pub start: *const c_void, pub name: *const c_char }
static WORDS: OnceLock<Vec<(usize, &'static CStr)>>   // sorted by start at init

// Live strand stacks. A slot is live iff id != 0. `size` is process-wide
// (Seq never overrides a single coroutine's stack), read from may's config at init.
const MAX_LIVE_STACKS: usize = 4096;
pub struct StackSlot { pub id: AtomicU64, pub top: AtomicUsize }   // 16 B; 64 KB static
static LIVE_STACKS: [StackSlot; MAX_LIVE_STACKS];
static STACK_SIZE: AtomicUsize;

#[no_mangle] pub unsafe extern "C" fn patch_seq_stack_overflow_init(table: *const WordEntry, n: usize);

pub(crate) fn prepare_thread();                        // idempotent per OS thread: ensure a 64 KB sigaltstack
                                                       // (safe anywhere — only the handler needs generator's to exist first)
pub(crate) fn enter_strand(id: u64) -> SlotGuard;      // 1. install_handler(): Once, sigaction SA_SIGINFO|SA_ONSTACK saving the
                                                       //    previous action — called from a generator stack, so generator's
                                                       //    init_once has already run and ours lands on top;
                                                       // 2. prepare_thread();
                                                       // 3. claim a free slot (CAS scan from a rotating cursor);
                                                       //    top = &local rounded up a page; STACK_SIZE = may config
pub(crate) struct SlotGuard;                           // Drop → id.store(0)

const SLACK: usize = 64 * 1024;                        // window below a stack still counted as its guard
unsafe extern "C" fn handler(sig, info, ctx);          // sp from ucontext (x86_64: gregs[REG_RSP]; aarch64: sp; macOS: __ss.__rsp/__sp)
```

Handler, in order: `addr = si_addr`; `sp = ucontext`; for every live slot
(`id ≠ 0`) test `is_overflow(sp, addr, top, STACK_SIZE)`; keep the match
with the smallest `top` (a strand that ran off its bottom also sits below
every stack further up). `is_overflow` has two shapes:

- **Guard hit** — `sp` within `[top − size − SLACK, top + SLACK)` and `addr`
  within `[top − size − SLACK, top − size)`: running on the stack, faulting
  just below it. The common case.
- **Ran off** — `sp < top − size − SLACK` and `addr` within `SLACK` of `sp`:
  the stack pointer walked past the strand's own bottom (a frame stepped
  over the guard page) and the fault is a stack access right there.
  Distance is unbounded, so the rule has none.

Neither: wild pointer from a frame well inside the stack, fault on the main
thread, fault between coroutines, more live strands than slots → restore
the saved disposition for `sig`, return. Slots stay claimed across yields —
the unit is the coroutine, not the thread — and are released when the
strand finishes. On overflow: report, `libc::_exit(70)`. The scan never
reads below `top − STACK_SIZE` (that is the guard page, or another
mapping); `STACK_SIZE` is `may`'s configured size × `size_of::<usize>()`,
`STACK_WORDS` the configured value, which is what the diagnostic's
`SEQ_STACK_SIZE=` shows.

On overflow, three `write(2)`s, then `libc::_exit(70)`:

```
seq: stack overflow in strand 1 (1048576 of 1048576 bytes used, SEQ_STACK_SIZE=131072)
seq: ~65482 non-tail frames, deepest: countdown countdown countdown countdown
seq: make the recursion tail-recursive, or raise SEQ_STACK_SIZE
```

Frame count = return addresses found in `[max(sp, bottom), top)`, 8-byte
aligned; "deepest" = the first eight, scanning upward, by source-level
name. A return address that falls in a non-Seq function sandwiched between
two table rows is attributed to the row below it — accepted. `SEQ_REPORT`
is **not** run (we do not return).

### Call sites — `crates/runtime/src/scheduler/spawn.rs`, `crates/runtime/src/weave/spawn.rs`

Both user-code coroutine closures begin with `prepare_thread()` then
`let _slot = enter_strand(id)` before running user code (the guard's
`Drop` releases the slot on every exit path). Weave closures are included
because a weave may be the first coroutine on a worker thread, and the
parser-nesting overflow happens inside one; weaves take an id from the
same `NEXT_STRAND_ID` counter.

`patch_seq_scheduler_init` calls `prepare_thread()` only (alt stack,
for uniformity; `scheduler_run` itself never runs user code, and the
handler must wait for the first generator).

### Signal plumbing — `crates/runtime/src/signal/handlers.rs`

One new generic helper next to the existing flag-handler installers:
`install_siginfo_handler(sig, handler, flags) -> Result<sigaction /* saved */>`.
`overflow.rs` owns the policy; `handlers.rs` keeps the `sigaction` mechanics.

## Not covered

- `--pure-inline`: `seq_main` runs on the main OS thread with no scheduler,
  handler, or alt stack; overflow there is the kernel's usual main-thread
  one. Dev-only mode (COMPILE_TIME open question).
- Unprobed Rust frames larger than a page inside the runtime: after LTO at
  `-O3`, none exist in a base-linked or full-linked binary (checkpoint 6).
  Should one appear, the ran-off shape still reports it — after the
  recursion has written into whatever is mapped below.
- More than 4096 live strands: the 4097th runs untracked (no diagnostic).
- A weave that hits an unrecoverable yield error blocks forever and keeps
  its slot (it already leaks its coroutine).
- Windows (stub, like `signal/`). Trappable overflow (decision 1).

## Checkpoints

1. **Done.** `crates/compiler/tests/stack_overflow.rs`: the reproducer at
   `-O0`, `-O3`, and default exits `70` (not a signal), stderr names
   `strand 1` and `countdown`; a 1000-deep recursion still completes.
2. **Done.** `codegen::stack_overflow_tests`: every `define` carries the
   attribute; `@seq_word_table` present, referenced from `@main`, registered
   after `scheduler_init` and before the first spawn.
3. **Done.** `scheduler::overflow::tests`: lookup (sorted, gaps, sentinel),
   scan (count, deepest-first, cap), `is_overflow` matrix (guard hit, ran
   off, wild pointer → chain, `size == 0`).
4. **Pending (seq-lisp).** Their repro (`seqc build src/repl.seq -O0`,
   `(s 1500)` and the 2500-nesting case) should exit 70 naming evaluator
   words. They hold the reproducer.
5. **Done.** `seq_countdown` machine code byte-identical with and without
   the attribute (`objdump --no-addresses`); 100k-deep valid recursion
   0.08–0.16 s either way. `benchmarks/run.sh` cannot gate this — its Seq
   sources predate 6.0 syntax (COMPILE_TIME §2).
6. **Done.** Linked binaries, not archives (the archives are LTO bitcode,
   `objdump` sees no functions): 0 functions with a >4 KB unprobed `sub rsp`
   in a base-linked and a full-linked (1293 rustls/sha2 symbols) binary at
   `-O3`.
7. **Done.** `cargo test --all` green (404 compiler unit, 547-case Seq
   integration suite, 510 runtime); `no_dead_code` in release green with no
   budget change — the module adds no capability symbols.
8. **Pending (aarch64).** Attribute accepted, inline-asm probes emitted,
   checkpoint 1 passes on the arm VM.

### Test expectations that changed with this design

Five pre-existing assertions pinned the exact `define` line or the function
count and gained the attribute / the sentinel: `codegen/tests.rs`
(`seq_main`, `seq_countdown`, `seq_{name}`, `seq_process` defines) and
`build_progress.rs` (hello world now reports 3 functions). Their intent is
unchanged.

## Rollout

One change: codegen (table, attribute, init call, sentinel) + runtime
(`overflow.rs` + `overflow/{impl_unix,handler,impl_stub,tests}.rs`, call
sites, `signal::handlers::install_siginfo_handler`) + tests. First-class
docs updated: `ARCHITECTURE.md` (stack-overflow section, exit 70, the
`SEQ_STACK_SIZE` unit), `language-guide.md` (resource-exhaustion row), the
`LANGUAGE_GAPS` Tier 2 entry and its checkpoint. **Not updated, same
`SEQ_STACK_SIZE`-in-bytes inaccuracy, left for a separate call:** `README.md`
(two places) and `TCO_GUIDE.md`. Follow-up issue to file: trappable
overflow (strand-failure reporting).
