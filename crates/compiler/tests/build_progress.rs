//! `seqc build` reports each phase on stderr as it happens and leaves
//! stdout alone — the acceptance criteria of issue #638
//! (`docs/design/COMPILE_TIME.md` §3).

use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use tempfile::TempDir;

const SEQC: &str = env!("CARGO_BIN_EXE_seqc");

const HELLO_SOURCE: &str = ": main ( -- )\n  \"Hello, World!\" io.write-line ;\n";

const CLANG_LINE: &str = "seqc: clang (compile + link): clang ";

#[test]
fn build_streams_progress_to_stderr_and_keeps_stdout_clean() {
    let tmp = TempDir::new().expect("create tempdir");
    let src = tmp.path().join("hello.seq");
    let bin = tmp.path().join("hello");
    fs::write(&src, HELLO_SOURCE).expect("write hello.seq");

    let mut child = Command::new(SEQC)
        .args(["build"])
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn seqc build");

    // Lines are written with `eprintln!` (unbuffered), so each phase's
    // start line is readable while that phase runs. Seeing the clang
    // command line and finding seqc still alive proves the output is
    // streamed, not flushed at exit.
    let stderr = BufReader::new(child.stderr.take().expect("piped stderr"));
    let mut lines = Vec::new();
    let mut clang_line_seen_while_running = false;
    for line in stderr.lines() {
        let line = line.expect("read stderr line");
        if line.starts_with(CLANG_LINE) {
            clang_line_seen_while_running |= child.try_wait().expect("poll seqc").is_none();
        }
        lines.push(line);
    }
    let output = child.wait_with_output().expect("seqc build exits");

    assert!(
        output.status.success(),
        "seqc build failed:\nstdout: {}\nstderr: {lines:?}",
        String::from_utf8_lossy(&output.stdout),
    );
    assert!(
        clang_line_seen_while_running,
        "clang line only appeared after seqc exited: {lines:?}"
    );

    // Stdout is exactly the result line — piped consumers see no change.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout,
        format!("Compiled {} -> {}\n", src.display(), bin.display())
    );

    // Stderr is one `seqc:` line per event, in phase order. hello world
    // defines two functions (`main` and `seq_main`).
    assert!(lines.iter().all(|l| l.starts_with("seqc: ")), "{lines:?}");
    assert_eq!(lines.len(), 7, "{lines:?}");
    assert_eq!(lines[0], "seqc: frontend: parse + typecheck");
    assert!(
        lines[1].starts_with("seqc: frontend: done in "),
        "{lines:?}"
    );
    assert_eq!(lines[2], "seqc: ir: generating LLVM IR");
    assert!(
        lines[3].starts_with("seqc: ir: done in ")
            && lines[3].contains(", 2 functions, ")
            && lines[3].ends_with(" bytes)"),
        "{lines:?}"
    );
    // The exact clang command: default -O3, this IR, this output, runtime + libm.
    assert!(
        lines[4].starts_with(&format!("{CLANG_LINE}-O3 -g ")),
        "{lines:?}"
    );
    assert!(
        lines[4].contains(&format!(" -o {}", bin.display())),
        "{lines:?}"
    );
    assert!(lines[4].contains(" -lseq_runtime -lm"), "{lines:?}");
    assert!(
        lines[5].starts_with("seqc: clang (compile + link): done in "),
        "{lines:?}"
    );
    assert!(lines[6].starts_with("seqc: total: "), "{lines:?}");
}
