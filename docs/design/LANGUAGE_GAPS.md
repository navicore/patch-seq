# Language Gap Review

## Intent

Identify where Seq falls short for a user expecting a usable general-purpose
language. Seq is intentionally eccentric — concatenative, stack-based, statically
typed — but eccentricity in *paradigm* shouldn't mean eccentricity in *capability*.
A user who accepts the stack model should still be able to write real programs
without hitting walls.

This is a prioritized gap analysis, not a feature wishlist. Each gap is rated by
how likely a motivated user is to hit it in the first week of serious use.

## Constraints

- Don't clone Factor, Forth, or Erlang — keep Seq's identity
- Don't break the concatenative composition model
- Don't add syntax that fights point-free style
- Don't weaken the type system
- Performance regressions in existing code are unacceptable

## Gap Analysis

### Tier 1: Blocking — users will hit these in the first hour

**No loops.** *(Mostly addressed: `times`, `each-integer` and `integer-fold`
ship in `std:loops` as recursion + TCO; `while`/`until` remain — they need
row-polymorphic quotation effects that cannot be expressed in stdlib.)*
Recursion-only iteration is the single biggest barrier to
adoption. TCO makes it *correct* but not *ergonomic*. Even experienced
concatenative programmers expect loop combinators. The performance angle is
addressed by register-based specialization (ARCHITECTURE §9); the ergonomic
angle needs loop *words*
(`times`, `while`, `until`, `each-integer`) that desugar to recursion or
get native codegen. Factor has `each`, `times`, `while`, `until` — these
are table-stakes.

**Stack juggling pain past 3 values.** `swap rot pick roll` hit a wall
fast. Named locals (like Factor's `[let` or `:> name`) are the standard
escape hatch. Even a minimal `let( a b -- )` that binds the top N values
to names within a block would eliminate the worst stack gymnastics. The aux
stack helps but is word-scoped and unnamed — it's a workaround, not a
solution.

**No functional record update.** Rebuilding a union value with one field
changed means re-supplying every field by position: `( state-input
state-pos 1 i.add state-line state-col make-pos state-accum state-tokens
make-state nip )`. seq-lisp's tokenizer has seven words (~150 lines of
`2 pick`/`3 pick`/`rot`) that exist only to change one field of a 4-field
state. A copy-and-update form (`TState{ accum: [ … ] }`) or a `with-field (
Struct Quotation -- Struct )` combinator is the point-free-compatible
answer to stack juggling for data — no names, no early return, pure.

### Tier 2: Frustrating — users will hit these in the first week

**Stack overflow corrupts the heap instead of failing.** *(Done as a clean
fatal error — #642: exit 70 with a diagnostic naming the deepest words.
Trapping it from Seq still needs a strand-failure channel.)* Non-tail
depth past the coroutine stack's capacity surfaces as `double free or
corruption`, a Rust panic in `variant_ops/access.rs`, or `SIGSEGV outside
the coroutine stack` — never as a catchable error. seq-lisp (recursion is
its only iteration) hits this at ~2000 non-tail frames and at ~2500 levels
of source nesting. A guard page plus a clean, ideally trappable, stack
overflow would turn a core dump into a diagnostic.

**Union values can't be narrowed after a predicate check.** `dup is-Ok? [
Ok-value … ] when` type-checks, but so does a bare `Ok-value` on a value
that may be `Err` — the accessor compiles and panics at runtime. There is
no way to say "inside this quotation the value *is* variant X", so the type
system cannot enforce that every variant is handled. Related: `match` arms
must destructure and rebuild even to pass a variant through (`EvalErr {
>message >span >stack } -> Make-EvalErr`); a brace-less arm that re-pushes
the value would make exhaustive `match` practical for the common "2 of 3
cases propagate" shape. Evidence from seq-lisp: 215 `is-err?` checks
against 2 `is-define?` checks, zero `match` in 5,800 lines, and two entire
bug classes (a third variant leaking into value positions; accessors
applied to the wrong variant) that narrowing would have rejected at
compile time. This is the "Flow typing through combinators" direction in
the ROADMAP with its motivating case in hand.

**No Result/Option in the type system.** `(value Bool)` is pervasive but
the compiler can't enforce that you check the Bool. A `Result T E` or even
`Result T` union with `match` would let the type system catch unhandled
errors. The `union` + `match` machinery already exists — this is a stdlib
+ convention issue more than a language issue.

**No standard iteration protocol.** *(Partly addressed: `map.each` and
`map.fold` exist; `map.entries`, `map.map` and string iteration remain.)*
`list.map`, `list.filter`, `list.fold`
exist but maps have no `map.each`, `map.fold`, or `map.map`. Strings have
no character iterator. There's no generic "iterable" concept. Users
building anything data-oriented will need to iterate maps immediately.

**String building is painful.** *(Partly addressed: `string.join` exists;
formatting and interpolation remain.)* Constructing output requires chains of
`string.concat`. A `string.join` (list of strings + separator → string)
and `string.format` or interpolation would cover 90% of cases. Even just
`join` on lists would be a huge quality-of-life win.

**No integer negation word.** *(Done: `i.neg` / `negate`.)* `0 swap i.-` is a constant papercut. `i.neg`
or `negate` is trivial to add.

**Union variants are limited to 4 fields.** Modeling anything with more
forces nested helper unions purely to fit: seq-lisp's tokenizer wraps
`TokPos` and `TokAccum` inside `TokState` only because of the limit, which
makes `state-line` a two-hop accessor and every state update a four-field
rebuild. If the limit is a runtime layout constraint, document why; if
not, raise it to 8.

### Tier 3: Limiting — users hit these when building real programs

**No modules / namespaces.** `include` dumps everything into global scope.
Two libraries defining `parse` will collide. No visibility control (public
vs private words). This becomes acute as programs grow past a few files.

**Typed arithmetic is verbose.** `i.+` vs `f.+` is honest about the type
system but tedious. Factor uses generic dispatch; that's complex. A lighter
approach: the compiler already knows the types at every point — could it
resolve `+` to `i.+` or `f.+` based on inferred stack types? This would
be syntactic sugar over existing infrastructure.

**Collection gaps.** Lists are O(n²) for building (each `lv` copies).
No sets. No sorted collections. No efficient append/prepend (no cons-list
or vector with amortized O(1)). Users doing any batch processing will feel
this. At minimum, `list.reverse`, `list.sort`, `list.concat` (two lists),
and `list.zip` are expected.

**No process spawning / shell execution.** Can't call external commands.
`os.exec` or `os.shell` that returns (stdout, stderr, exit-code) is
essential for scripting use cases.

**No date/time formatting.** `time.now` returns epoch microseconds but there's
no way to format or parse timestamps.

### Tier 4: Polish — users notice these when comparing to other languages

**No documentation generation.** Comments are freeform. No structured
doc-comments that tools can extract.

**No `cond`-style multi-way dispatch beyond `match`.** `match` works on
unions, but a general `cond` for cascading boolean conditions (like Lisp's
`cond`) would reduce nested `if/else/then` chains. *(Note: `cond` exists
as a builtin but its usage pattern is unclear from the type signature.)*

**No first-class error messages.** `(value Bool)` gives no information
about *what* went wrong. A `(value String Bool)` convention or a proper
Error variant would help debugging.

**No REPL-driven development story.** The TUI REPL exists but there's no
`:reload` or hot-reload for iterating on definitions.

## Recommended Priority

1. **Loop combinators** — `times`, `each-integer`, `while` (stdlib words
   backed by recursion+TCO initially, native loops later via LOOP_LOWERING)
   *— `times` and `each-integer` shipped; `while` remains.*
2. **Map iteration** — `map.each`, `map.fold`, `map.entries`
   *— `map.each` and `map.fold` shipped; `map.entries` remains.*
3. **String utilities** — `string.join`, `i.neg`, `list.reverse` *— shipped.*
4. **Result convention** — stdlib `Result` union + `result.map`,
   `result.bind` combinators
5. **Named locals** — even a minimal form drastically improves readability
6. **Arithmetic sugar** — resolve `+` `-` `*` `/` from inferred types *— shipped.*
7. **Variant narrowing** — flow-type `is-X?` quotations; reject bare
   `X-field` outside a narrowing (ROADMAP: flow typing through combinators)
8. **Stack-overflow safety** — guard page + clean failure, ideally trappable
   *— shipped as a clean fatal error (exit 70); not yet trappable.*

## Checkpoints

- Can write FizzBuzz without stack pain → loops + string building
- Can write a CLI tool that reads JSON, transforms, writes JSON → iteration + error handling
- Can write a multi-file project without name collisions → modules
- Can write an HTTP service with structured error responses → Result type + string formatting
- Can pattern-match every variant of a union and have the compiler reject a missed one → narrowing + `match`
- Can overflow the stack and get an error, not a core dump → stack-overflow safety *— shipped*
