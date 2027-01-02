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

**Status: implemented (#640).** The cause was forced inlining across
mutually recursive word cycles, not LLVM's ordinary inline threshold.

#### Measurement (2027-01-01, clang 18.1.3)

The current compiler reproduced the reported 818-function, 2,356,110-byte
seq-lisp IR exactly. On Clang 18's new pass manager, `-mllvm -time-passes`
reports only IR parsing; `-ftime-report` and `-ftime-trace` provide the
useful breakdown.

The unprofiled `clang -O3 -g -c` run took **12m26s** and peaked at
**2.05 GiB**. The profiled run showed:

| Phase | Wall time |
|---|---:|
| Middle-end optimization passes | 82.8 s |
| Middle-end analyses | 7.0 s |
| Machine-code generation passes | 699.2 s |
| — Greedy register allocation | 367.3 s |
| — Register coalescing | 61.7 s |

Nine evaluator functions accounted for nearly all the machine-code time.
`seq_eval_all_quiet` alone took 167.7 s and `seq_eval_all_print` 136.5 s.
The optimized IR was **279 MB**: each of those nine functions grew to
24.5–25 MB and roughly 200,000 calls.

Seq marked small words `alwaysinline` unless they directly called
themselves. That check missed mutual recursion. LLVM's always-inliner
repeatedly copied the evaluator's recursive cycle into each root function;
register allocation then bore the cost. Bounding the normal inliner or
adding `noinline` by instruction count would not address the mechanism.

#### Fix

Codegen now uses the existing Tarjan-SCC `CallGraph` analysis and withholds
`alwaysinline` from every word in a direct or mutual recursive cycle.
Small non-recursive words remain force-inlined. There are no new Clang
flags, semantic changes, or non-deterministic IR inputs.

For seq-lisp this removes the attribute from 115 recursive words and keeps
it on 466 other small words. The emitted input IR remains 2.35 MB.

#### Validation

| Build / check | Before | After |
|---|---:|---:|
| Current seq-lisp IR, `clang -O3 -g -c` | 745.8 s | **2.23 s** |
| Current seq-lisp, full `seqc build -O3` | — | **4.56 s** |
| Peak RSS | 2.05 GiB | **149 MB** |
| Current seq-lisp, `-O0` | 8.29 s | **1.16 s** |
| Archived pre-change seq-lisp, `-O3` | — | **2.49 s** |
| Eight seq-lisp Seq tests, sequential build + run | ~25 min | **15.25 s** |
| seq-lisp Lisp suite | 616/0 | 616/0, identical output |
| seq-lisp suite runtime, six-run median | 2.529 s | 2.329 s |
| 1M-call mutual-recursion test, eight-run median | 99.55 ms | 60.68 ms |

`examples/language/recursion.seq` emits byte-identical IR before and after
the fix, covering direct recursion and its non-recursive helpers.

The repository's `benchmarks/run.sh` is not currently a valid Seq gate: all
six checked-in Seq benchmark sources still use the removed pre-6.0 `else`
syntax, so the runner reports `SKIP` for Seq. That unrelated migration was
left out of #640; the before/after IR and targeted runtime checks above are
the performance evidence for this change.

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
(`-c -ftime-report`, optionally with `-ftime-trace`) need only `--keep-ir`;
the runtime archive directory is removed when the build ends.

### 4. Parallel `seqc test`

**Status: implemented (#639).** Test compilation is concurrent; test
execution remains sequential in discovery order because test binaries may
share ports, files, or other resources. Results retain deterministic
discovery order and per-file error attribution.

`seqc test --jobs N` controls concurrency. The default is the available
CPU count capped at four, which provides a conservative memory bound for
heavy compilations; `--jobs 1` restores sequential compilation. Runtime
archives and generated test artifacts use per-invocation unique paths so
concurrent compilations cannot clobber one another.

Measurements on the 16-core development machine:

| Suite | `--jobs 1` | `--jobs 4` | Result |
|---|---:|---:|---|
| seq-lisp's eight suites | 13.17 s | **5.19 s** | 9/9, identical output |
| patch-seq integration suite | 27.08 s | **19.78 s** | 547/547, identical output |

The seq-lisp measurement used temporary copies with hyphenated filenames
and `test-main` wrappers to satisfy the current runner's discovery rules;
the source repository was not modified. Its phase-1 test migration will
make those adaptations unnecessary.

## What This Does NOT Fix

- **IR size itself.** 2.3 MB for 5.8k lines is a lot of stack-shuffle
  code; reducing it is a separate codegen topic.
- **General runtime speed.** Register-based specialization remains the
  mechanism for hot recursive loops (ARCHITECTURE §9); #640 only removes
  pathological forced inlining.
- **Clang availability.** Build still requires a system clang.

## Open Questions

- Should the dev default be `-O0` when `--instrument` or `--pure-inline`
  is used (those are dev-only modes today)?

## Checkpoints

1. Pass timing recorded here for the seq-lisp IR, naming the dominant
   phase. **Done (#640):** machine-code generation, especially register
   allocation, after forced inlining across mutual recursion.
2. `seqc build -O0` on seq-lisp completes end-to-end in under 10 s.
   **Done (#637):** 6.2–6.6 s with debug info, 4.0–4.9 s with
   `--no-debug`. **After #640:** 1.16 s with debug info.
3. seq-lisp main build at the default level takes under 60 s *with or
   without* the wrapper-word change. **Done (#640):** 4.56 s current,
   2.49 s for the archived pre-change tree.
4. `seqc test` on seq-lisp's eight tests finishes in under 2 min wall on
   16 cores. **Done (#639): 5.19 s with four jobs; failures retain
   per-file attribution.**
5. No runtime regression at the default level. **Targeted checks passed;
   the standard runner awaits migration of its Seq sources to 6.0 syntax.**
