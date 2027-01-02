//! A deep non-tail recursion ends the process with the stack-overflow
//! diagnostic and exit code 70 — no signal, no core dump — at every
//! optimisation level, while a recursion that fits still completes. This is
//! the end-to-end check for issue #642 (docs/design/done/STACK_OVERFLOW.md): the
//! built binary runs against the linked runtime archive, so the handler,
//! alternate signal stack and word table are exercised for real.

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use tempfile::TempDir;

const SEQC: &str = env!("CARGO_BIN_EXE_seqc");

const PROBE: &str = "\"probe-stack\"=\"inline-asm\"";

/// Non-tail recursion. The `string` round-trip keeps LLVM from
/// accumulator-loop-ifying it at `-O3`, which would make it constant-stack.
const SOURCE: &str = ": countdown ( Int -- Int ) \
  dup 0 i.= [ ] [ 1 i.- countdown int->string string->int drop 1 i.+ ] if ; \
: main ( -- Int ) DEPTH countdown int->string io.write-line 0 ; ";

fn build(tmp: &TempDir, source: &str, name: &str, args: &[&str]) -> (std::path::PathBuf, String) {
    let src = tmp.path().join(format!("{name}.seq"));
    fs::write(&src, source).expect("write source");
    let bin = tmp.path().join(name);
    let output = Command::new(SEQC)
        .arg("build")
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .args(args)
        .output()
        .expect("run seqc build");
    assert!(
        output.status.success(),
        "{name}: seqc build {args:?} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ir = bin.with_extension("ll");
    let ir = fs::read_to_string(ir).unwrap_or_default();
    (bin, ir)
}

fn run(bin: &std::path::Path) -> (std::process::ExitStatus, String, String) {
    let output = Command::new(bin)
        .env_remove("SEQ_STACK_SIZE")
        .output()
        .expect("run built binary");
    (
        output.status,
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn deep_non_tail_recursion_fails_cleanly_at_every_opt_level() {
    let tmp = TempDir::new().expect("tempdir");
    let source = SOURCE.replace("DEPTH", "100000");

    for (name, args) in [
        ("default", vec![]),
        ("o0", vec!["-O0"]),
        ("o3", vec!["-O3"]),
    ] {
        let (bin, _) = build(&tmp, &source, name, &args);
        let (status, stdout, stderr) = run(&bin);

        assert_eq!(
            status.code(),
            Some(70),
            "{name}: expected exit code 70, got {status:?}; stderr:\n{stderr}"
        );
        assert!(
            status.signal().is_none(),
            "{name}: died by signal {:?} (core dump); stderr:\n{stderr}",
            status.signal()
        );
        assert!(
            !stdout.contains("100000"),
            "{name}: must not complete; stdout: {stdout:?}"
        );
        assert!(
            stderr.contains("seq: stack overflow in strand 1 ("),
            "{name}: no strand line; stderr:\n{stderr}"
        );
        // The real stack is 1 MiB: `SEQ_STACK_SIZE` reaches `generator` in
        // words, so 131072 means 131072 * 8 bytes.
        assert!(
            stderr.contains("of 1048576 bytes used, SEQ_STACK_SIZE=131072)"),
            "{name}: no size line; stderr:\n{stderr}"
        );
        // Source-level word names, deepest first: the recursive word is the
        // frame right above the runtime calls that faulted.
        assert!(
            stderr.contains(" non-tail frames, deepest: countdown countdown"),
            "{name}: deepest words not named; stderr:\n{stderr}"
        );
        assert!(
            stderr.contains("seq: make the recursion tail-recursive, or raise SEQ_STACK_SIZE"),
            "{name}: no hint line; stderr:\n{stderr}"
        );
    }
}

#[test]
fn recursion_that_fits_still_completes() {
    let tmp = TempDir::new().expect("tempdir");
    let source = SOURCE.replace("DEPTH", "1000");
    let (bin, _) = build(&tmp, &source, "fits", &[]);
    let (status, stdout, stderr) = run(&bin);
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert_eq!(stdout, "1000\n");
    assert!(stderr.is_empty(), "no diagnostics expected: {stderr}");
}

#[test]
fn kept_ir_probes_every_function_and_registers_the_table() {
    let tmp = TempDir::new().expect("tempdir");
    let source = SOURCE.replace("DEPTH", "100000");
    let (_, ir) = build(&tmp, &source, "ir", &["--keep-ir"]);
    assert!(!ir.is_empty(), "--keep-ir left no .ll beside the binary");

    let defines: Vec<&str> = ir.lines().filter(|l| l.starts_with("define ")).collect();
    assert!(
        defines.len() >= 4,
        "countdown, seq_main, main, sentinel:\n{defines:#?}"
    );
    for line in &defines {
        let probe = line
            .find(PROBE)
            .unwrap_or_else(|| panic!("no probe-stack: {line}"));
        if let Some(dbg) = line.find("!dbg") {
            assert!(probe < dbg, "attribute must precede !dbg: {line}");
        }
    }
    let rows = ir
        .split("@seq_word_table = private constant [")
        .nth(1)
        .and_then(|rest| rest.split('[').nth(1))
        .and_then(|body| body.split(']').next())
        .expect("table body")
        .lines()
        .filter(|l| l.contains("{ ptr, ptr }"))
        .count();
    assert!(rows >= 3, "countdown, seq_main, sentinel; got {rows}");
    assert!(
        ir.contains(&format!(
            "@seq_word_table = private constant [{rows} x {{ ptr, ptr }}] ["
        )),
        "declared size differs from {rows} rows"
    );
    assert!(
        ir.contains(&format!(
            "  call void @patch_seq_stack_overflow_init(ptr @seq_word_table, i64 {rows})"
        )),
        "runtime receives {rows} rows"
    );
}
