use std::fs;
use std::process::Command;

const SEQC: &str = env!("CARGO_BIN_EXE_seqc");

#[test]
fn lint_parse_error_exits_nonzero() {
    let dir = tempfile::tempdir().expect("create temporary lint directory");
    let source = dir.path().join("invalid.seq");
    fs::write(&source, ": main ( -- )\n    else\n;\n").expect("write invalid Seq source");

    let output = Command::new(SEQC)
        .args(["lint", "--deny-warnings"])
        .arg(&source)
        .output()
        .expect("run seqc lint");

    assert!(
        !output.status.success(),
        "seqc lint succeeded after a parse error\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Parse error"),
        "parse failure was not reported\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
