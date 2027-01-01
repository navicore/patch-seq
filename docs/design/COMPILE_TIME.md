# Compile Time Predictability

## Intent

Seq emits LLVM IR and shells out to `clang -O3` to produce a binary. On
real programs that compile is slow and — worse — **unpredictable**: a
20-line change to seq-lisp moved its build from ~25 s to 639 s. This
document records the evidence, the hypothesis, and a plan to make compile
time (a) controllable for the dev loop and (b) bounded for release builds.

This is the compile-time sibling of [Loop Lowering](done/LOOP_LOWERING.md),
which addresses runtime performance.

## Evidence (seq-lisp, seqc 7.7.6, clang 18.1.3, 2026-12)

seq-lisp is ~5.8k lines of Seq; its evaluator is one cluster of ~250
mutually recursive words. The emitted IR for the main binary is 2.3 MB:
802 functions, 9,706 calls, 894 `musttail` calls.

`seqc build` invokes, with no way to change the level:

```
clang -O3 -g X.ll -o X -L /tmp/seq_runtime_full_<pid> -lseq_runtime -lm -Wl,--gc-sections
```

| Measurement | Time |
|---|---|
| `clang -O0 -c` on the IR | 3.5 s |
| `clang -O1 -c` | 21 s |
| `clang -O2 -c` (before the change) | 23.5 s |
| `clang -O2 -c` (after a ~20-line change: one new wrapper word, ~18 call sites redirected) | > 200 s |
| Full `seqc build`, main binary (after) | **639 s** |
| `seqc build tests/seq/test_error_handling.seq` (includes the evaluator) | **391 s** |
| `…test_lsp_features.seq` | 391 s |
| `…test_eval.seq`, `test_macros.seq` | > 6.5 min (not run to completion) |
| Four tests that don't include the evaluator | ≤ 1 s each |

Observations:

- The time is in `clang -cc1 -emit-obj` (98 % CPU, flat memory) — the
  optimizer, not the linker and not seqc's own IR generation (~1 s).
- It is highly sensitive to call-graph *shape*. Adding a wrapper word that
  is called from a non-tail position inside a self-recursive word was
  enough to cross from 25 s into minutes. The same source with the wrapper
  in tail position stayed at 25 s.
- The blowup only affects programs with a dense recursive cluster. Small
  programs are unaffected, which is why it went unnoticed.
- Nothing in `seqc build`'s output distinguishes "compiling" from "hung";
  a 3-hour investigation was spent on what was a slow compile.
- It is a **memory** blowup as well: a single `-O3` build of the seq-lisp
  main binary peaks at **2.2 GiB** RSS over 673 s. Five concurrent builds
  (main + test binaries) locked a 30 GB workstation with swap thrash.
  `seqc test` compiling several files at once, or CI sharing a runner, will
  hit this. Bound builds (`nice`, cgroup `MemoryMax`) until the root cause
  is fixed; parallel compilation (#639) must stay within a memory budget.

## Constraints

- Release-build runtime performance must not regress. If bounding the
  inliner costs runtime speed, that trade is made explicitly, with numbers
  from `benchmarks/`, not by default.
- No change to Seq semantics or to IR generation's determinism.
- Keep the clang dependency honest: print what is being run and how long
  it took.

## Approach

### 1. Expose the optimization level

`seqc build -O<0|1|2|3|s|z>` passed through to clang; default unchanged.
`-O0` turns a 10-minute dev loop into 4 seconds. Also surface `-g`
separately so debug info is a choice rather than always on.

**Status: done (#637).** `seqc build -O<0|1|2|3|s|z>` (long form
`--optimize`), `-g` / `--no-debug`; defaults unchanged (`-O3 -g`).
Checkpoint 2, seq-lisp `src/repl.seq` with release seqc on the 16-core
box, three runs each:

| Build | End to end | Peak RSS |
|---|---|---|
| `-O0` | 6.2 – 6.6 s | 500 MB |
| `-O0 --no-debug` | 4.0 – 4.9 s | 460 MB |

Two facts learned while implementing:

- **clang's `-g` is a no-op for seqc.** The IR already carries
  `!llvm.dbg.*` metadata, and clang emits whatever debug info a `.ll`
  contains regardless of `-g`, `-g0`, or nothing — the three produce
  byte-identical objects. So `--no-debug` is a codegen choice (the IR
  is emitted without debug metadata), not a clang flag, and `-g` stays
  only to keep the default command line unchanged.
- **The 3.5 s above was measured without debug info.** With it, `clang
  -O0` on today's IR (818 functions, 2.4 MB) is ~6.4 s; without, ~4.3 s
  — the same 2 s DWARF cost seen at `-O3`. What remains at `-O0` is the
  backend itself, not metadata; that is §2's to explain.

The open question below (a `-O0` default for `--instrument` /
`--pure-inline`) is still open.

### 2. Identify and bound the blowup

Hypothesis: the LLVM inliner expanding across the recursive word cluster
(superlinear in the number of mutually recursive functions), since Seq
words are emitted as separate functions with many call sites each.

First step is measurement, not guessing: run clang with
`-mllvm -time-passes` on the seq-lisp IR before/after the change and
record which pass dominates. Candidates depend on that answer:

- Inliner: emit `noinline` on word functions above an instruction
  threshold, or pass `-mllvm -inline-instr-limit=<n>` /
  `-inline-threshold=<n>`; measure runtime impact with `benchmarks/`.
- A different pass (e.g. stack coloring or correlated propagation on very
  large functions): bound that pass instead.
- Shape of self-tail-recursion: specialization lowers specializable
  self-recursive words to register variants with a `musttail` self-call
  (ARCHITECTURE §9), so that is the inliner's input to measure. (The
  `--loop-opt` experiment, which would have removed the `musttail` calls
  entirely, is no longer in the tree.)

The goal is **predictability**: a small source change must not change
compile time by 25×.

### 3. Progress output

`seqc build` prints, to stderr: IR size after emission, the exact
clang command, and elapsed time per phase. Cheap, and it converts a
"hang" into a number.

**Status: done (#638).** Every phase announces itself before it starts,
so the last line on stderr always names the phase that is running.
Link is not a separate phase — one clang invocation compiles and links —
so it is reported as part of clang:

```
seqc: frontend: parse + typecheck
seqc: frontend: done in 26 ms
seqc: ir: generating LLVM IR
seqc: ir: done in 3 ms, 270 functions, 322 kB (321869 bytes)
seqc: clang (compile + link): clang -O3 -g /tmp/t.ll -o t -L /tmp/seq_runtime_base_512927 -lseq_runtime -lm -Wl,--gc-sections
seqc: clang (compile + link): done in 573 ms
seqc: total: 647 ms
```

stdout is unchanged (`Compiled X -> Y`), so piped and LSP use is
unaffected. On failure the stream stops at the phase that failed — no
`done in` for it — and `Error: …` follows; a failed clang leaves the
`.ll` in place so the printed command can be re-run by hand. The library
is silent unless a caller passes a reporter
(`seqc::compile_file_with_progress`); `seqc test`, script mode and the
REPL still compile silently. The clang line is a shell command that can
be re-run by hand for §2's measurements — compile-only runs
(`-c -mllvm -time-passes`) need only `--keep-ir`; the runtime archive
directory is removed when the build ends.

### 4. Parallel `seqc test`

Test binaries are independent; compile them concurrently (bounded by core
count). seq-lisp's eight tests go from ~25 min sequential to a few minutes
on 16 cores even before item 2 lands.

## What This Does NOT Fix

- **IR size itself.** 2.3 MB for 5.8k lines is a lot of stack-shuffle
  code; reducing it is a separate codegen topic.
- **Runtime speed.** That is Loop Lowering's concern.
- **Clang availability.** Build still requires a system clang.

## Open Questions

- Is the dominant pass the inliner? (`-time-passes` answers this in one
  run.)
- Is there an instruction threshold below which `noinline` is free at
  runtime? Seq already knows word sizes at emission time.
- Should the dev default be `-O0` when `--instrument` or `--pure-inline`
  is used (those are dev-only modes today)?

## Checkpoints

1. `-time-passes` output recorded here for the seq-lisp IR, naming the
   dominant pass.
2. `seqc build -O0` on seq-lisp completes end-to-end in under 10 s.
   **Done (#637):** 6.2–6.6 s with debug info, 4.0–4.9 s with
   `--no-debug` (§1).
3. seq-lisp main build at the default level takes under 60 s *with or
   without* the wrapper-word change.
4. `seqc test` on seq-lisp's eight tests finishes in under 2 min wall on
   16 cores.
5. `benchmarks/` unchanged at the default level.
