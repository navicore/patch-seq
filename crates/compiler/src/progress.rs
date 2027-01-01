//! Build progress reporting for `seqc build` (issue #638;
//! `docs/design/COMPILE_TIME.md` §3).
//!
//! The library never prints on its own. [`compile_file_with_progress`]
//! hands each milestone of a build to a caller-supplied reporter as a
//! [`BuildEvent`]; the `seqc build` subcommand passes [`report_to_stderr`],
//! which prints one line per event. Every phase announces itself before it
//! starts, so the last line on stderr always names the phase that is
//! running: a ten-minute `clang -O3` reads as a number, not a hang. Stdout
//! is untouched, so piped and LSP use of `seqc` is unaffected.
//!
//! [`compile_file_with_progress`]: crate::compile_file_with_progress

use std::process::Command;
use std::time::Duration;

/// A milestone reported by [`compile_file_with_progress`], in order.
///
/// A phase's `Finished` event follows its `Started` event only on success;
/// the stream stops at the first error.
///
/// [`compile_file_with_progress`]: crate::compile_file_with_progress
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildEvent {
    /// Reading, parsing, include resolution and type checking have begun.
    FrontendStarted,
    /// Parsing and type checking succeeded, having taken `elapsed`.
    FrontendFinished { elapsed: Duration },
    /// LLVM IR generation has begun.
    IrStarted,
    /// IR generation produced `bytes` of textual IR defining `functions`
    /// functions, in `elapsed`.
    IrFinished {
        elapsed: Duration,
        bytes: usize,
        functions: usize,
    },
    /// About to run `command`, the exact shell line for the clang step.
    /// One invocation both compiles and links.
    ClangStarted { command: String },
    /// clang compiled and linked the executable, having taken `elapsed`.
    ClangFinished { elapsed: Duration },
    /// The executable is in place; the whole build took `total`.
    Done { total: Duration },
}

/// The `seqc build` reporter: one line per event on stderr.
///
/// Pass to [`compile_file_with_progress`] as the reporter.
///
/// [`compile_file_with_progress`]: crate::compile_file_with_progress
pub fn report_to_stderr(event: BuildEvent) {
    eprintln!("{}", format_event(&event));
}

/// Render an event as one line, without a trailing newline.
///
/// Pure, so the output can be asserted in tests and reused by other
/// front ends (a prefix or a log sink of their own).
pub fn format_event(event: &BuildEvent) -> String {
    const FRONTEND: &str = "seqc: frontend";
    const IR: &str = "seqc: ir";
    const CLANG: &str = "seqc: clang (compile + link)";
    match event {
        BuildEvent::FrontendStarted => format!("{FRONTEND}: parse + typecheck"),
        BuildEvent::FrontendFinished { elapsed } => {
            format!("{FRONTEND}: done in {}", fmt_elapsed(elapsed))
        }
        BuildEvent::IrStarted => format!("{IR}: generating LLVM IR"),
        BuildEvent::IrFinished {
            elapsed,
            bytes,
            functions,
        } => format!(
            "{IR}: done in {}, {functions} functions, {}",
            fmt_elapsed(elapsed),
            fmt_bytes(*bytes)
        ),
        BuildEvent::ClangStarted { command } => format!("{CLANG}: {command}"),
        BuildEvent::ClangFinished { elapsed } => {
            format!("{CLANG}: done in {}", fmt_elapsed(elapsed))
        }
        BuildEvent::Done { total } => format!("seqc: total: {}", fmt_elapsed(total)),
    }
}

/// `1.02 s` for a second or more, `412 ms` to a millisecond, `312 µs`
/// below that: readable for a sub-second small build (no bare `0 ms`)
/// and a ten-minute clang run alike.
fn fmt_elapsed(elapsed: &Duration) -> String {
    if elapsed.as_secs() >= 1 {
        format!("{:.2} s", elapsed.as_secs_f64())
    } else if elapsed.as_millis() >= 1 {
        format!("{} ms", elapsed.as_millis())
    } else {
        format!("{} µs", elapsed.as_micros())
    }
}

/// `2.3 MB (2341203 bytes)`: the rounded figure for reading, the exact
/// count for comparing two builds. Decimal units, as in the compile-time
/// design doc's measurements. Below 1 kB the exact count alone.
fn fmt_bytes(bytes: usize) -> String {
    let exact = format!("{bytes} bytes");
    if bytes >= 1_000_000 {
        format!("{:.1} MB ({exact})", bytes as f64 / 1e6)
    } else if bytes >= 1_000 {
        format!("{:.0} kB ({exact})", bytes as f64 / 1e3)
    } else {
        exact
    }
}

/// Functions `define`d in textual LLVM IR. Our emission always starts a
/// top-level `define` on its own line; `declare` lines are runtime
/// declarations, not generated code.
pub(crate) fn count_functions(ir: &str) -> usize {
    ir.lines()
        .filter(|line| line.starts_with("define "))
        .count()
}

/// Render a [`Command`] as a POSIX shell line, quoting any word the shell
/// would otherwise split or expand, so the clang step can be re-run by
/// hand (for instance with `-mllvm -time-passes` added).
pub(crate) fn shell_command(command: &Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|word| shell_word(&word.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Quote `word` for a POSIX shell unless it is already a plain word.
fn shell_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_word_quotes_only_when_needed() {
        assert_eq!(shell_word("-Wl,--gc-sections"), "-Wl,--gc-sections");
        assert_eq!(
            shell_word("/tmp/seq_runtime_full_42"),
            "/tmp/seq_runtime_full_42"
        );
        assert_eq!(shell_word(""), "''");
        assert_eq!(shell_word("my file.ll"), "'my file.ll'");
        assert_eq!(shell_word("it's"), "'it'\\''s'");
        assert_eq!(shell_word("~"), "'~'");
    }

    #[test]
    fn shell_command_joins_program_and_args() {
        let mut cmd = Command::new("clang");
        cmd.args(["-O3", "-g", "/tmp/a b.ll", "-o", "x"]);
        assert_eq!(shell_command(&cmd), "clang -O3 -g '/tmp/a b.ll' -o x");
    }

    #[test]
    fn count_functions_counts_only_definitions() {
        let ir = "; Function Attrs: nounwind\n\
                  define ptr @seq_main(ptr %stack) {\nret ptr %stack\n}\n\n\
                  define i32 @main(i32 %argc, ptr %argv) {\nret i32 0\n}\n\n\
                  declare ptr @patch_seq_write(ptr)\n\
                  ; define is not a function here\n";
        assert_eq!(count_functions(ir), 2);
    }

    #[test]
    fn fmt_elapsed_switches_units_at_one_second() {
        assert_eq!(fmt_elapsed(&Duration::from_micros(312)), "312 µs");
        assert_eq!(fmt_elapsed(&Duration::from_millis(4)), "4 ms");
        assert_eq!(fmt_elapsed(&Duration::from_millis(999)), "999 ms");
        assert_eq!(fmt_elapsed(&Duration::from_millis(1020)), "1.02 s");
        assert_eq!(fmt_elapsed(&Duration::from_secs(639)), "639.00 s");
    }

    #[test]
    fn fmt_bytes_gives_rounded_and_exact() {
        assert_eq!(fmt_bytes(712), "712 bytes");
        assert_eq!(fmt_bytes(15_650), "16 kB (15650 bytes)");
        assert_eq!(fmt_bytes(2_341_203), "2.3 MB (2341203 bytes)");
    }

    #[test]
    fn lines_for_a_slow_build() {
        let secs = Duration::from_secs_f64;
        let lines = [
            BuildEvent::FrontendStarted,
            BuildEvent::FrontendFinished {
                elapsed: Duration::from_millis(410),
            },
            BuildEvent::IrStarted,
            BuildEvent::IrFinished {
                elapsed: secs(1.02),
                bytes: 2_341_203,
                functions: 802,
            },
            BuildEvent::ClangStarted {
                command: "clang -O3 -g repl.ll -o repl".to_string(),
            },
            BuildEvent::ClangFinished {
                elapsed: secs(639.41),
            },
            BuildEvent::Done {
                total: secs(640.84),
            },
        ]
        .map(|event| format_event(&event));
        assert_eq!(
            lines,
            [
                "seqc: frontend: parse + typecheck",
                "seqc: frontend: done in 410 ms",
                "seqc: ir: generating LLVM IR",
                "seqc: ir: done in 1.02 s, 802 functions, 2.3 MB (2341203 bytes)",
                "seqc: clang (compile + link): clang -O3 -g repl.ll -o repl",
                "seqc: clang (compile + link): done in 639.41 s",
                "seqc: total: 640.84 s",
            ]
        );
    }
}
