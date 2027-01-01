//! `seqc build -O<LEVEL>` / `--no-debug` reach clang as the documented
//! flags, and the default invocation is unchanged (`-O3 -g`) — issue #637,
//! `docs/design/COMPILE_TIME.md` §1. The clang command line asserted here is
//! the one #638 reports on stderr.

use std::fs;
use std::process::Command;

use tempfile::TempDir;

const SEQC: &str = env!("CARGO_BIN_EXE_seqc");

const HELLO_SOURCE: &str = ": main ( -- )\n  \"Hello, World!\" io.write-line ;\n";

const CLANG_LINE: &str = "seqc: clang (compile + link): ";

struct Build {
    dir: TempDir,
    src: std::path::PathBuf,
    builds: usize,
}

impl Build {
    fn new() -> Self {
        let dir = TempDir::new().expect("create tempdir");
        let src = dir.path().join("hello.seq");
        fs::write(&src, HELLO_SOURCE).expect("write hello.seq");
        Build {
            dir,
            src,
            builds: 0,
        }
    }

    /// Run `seqc build` with `args` and return the clang command line it
    /// reported, without the `seqc: clang (compile + link): ` prefix.
    fn clang_line(&mut self, args: &[&str]) -> String {
        self.builds += 1;
        let bin = self.dir.path().join(format!("hello{}", self.builds));
        let output = Command::new(SEQC)
            .arg("build")
            .arg(&self.src)
            .arg("-o")
            .arg(&bin)
            .args(args)
            .output()
            .expect("run seqc build");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "seqc build {args:?} failed:\n{stderr}"
        );
        let line = stderr
            .lines()
            .find(|line| line.starts_with(CLANG_LINE))
            .unwrap_or_else(|| panic!("no clang line for {args:?}:\n{stderr}"));
        line[CLANG_LINE.len()..].to_string()
    }
}

#[test]
fn opt_level_is_passed_through_to_clang() {
    let mut build = Build::new();
    for (args, flag) in [
        (vec!["-O0"], "-O0"),
        (vec!["-O1"], "-O1"),
        (vec!["-O2"], "-O2"),
        (vec!["-O3"], "-O3"),
        (vec!["-Os"], "-Os"),
        (vec!["-Oz"], "-Oz"),
        // Separated short value and the long form parse the same.
        (vec!["-O", "0"], "-O0"),
        (vec!["--optimize", "s"], "-Os"),
        (vec!["--optimize=z"], "-Oz"),
    ] {
        let line = build.clang_line(&args);
        assert!(
            line.starts_with(&format!("clang {flag} -g ")),
            "{args:?} -> {line}"
        );
    }
}

#[test]
fn debug_info_is_a_choice_and_defaults_to_on() {
    let mut build = Build::new();
    // Default output is unchanged: -O3 -g.
    assert!(build.clang_line(&[]).starts_with("clang -O3 -g "));
    // --no-debug drops -g and nothing else; -g states the default explicitly.
    let line = build.clang_line(&["--no-debug"]);
    assert!(line.starts_with("clang -O3 "), "{line}");
    assert!(!line.contains(" -g "), "{line}");
    assert!(build.clang_line(&["-g"]).starts_with("clang -O3 -g "));
    assert!(build.clang_line(&["--debug"]).starts_with("clang -O3 -g "));
    // The last of -g / --no-debug wins.
    let line = build.clang_line(&["-g", "--no-debug"]);
    assert!(
        line.starts_with("clang -O3 ") && !line.contains(" -g "),
        "{line}"
    );
    assert!(
        build
            .clang_line(&["--no-debug", "-g"])
            .starts_with("clang -O3 -g ")
    );
    // Combines with -O.
    assert!(
        build
            .clang_line(&["-O0", "--no-debug"])
            .starts_with("clang -O0 ")
    );
}

#[test]
fn invalid_opt_level_is_a_usage_error() {
    let tmp = TempDir::new().expect("create tempdir");
    let src = tmp.path().join("hello.seq");
    fs::write(&src, HELLO_SOURCE).expect("write hello.seq");
    let output = Command::new(SEQC)
        .args(["build"])
        .arg(&src)
        .arg("-o")
        .arg(tmp.path().join("hello"))
        .arg("-O4")
        .output()
        .expect("run seqc build");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("invalid value '4'"), "{stderr}");
    // A usage error stops before the build starts.
    assert!(!stderr.contains("seqc: "), "{stderr}");
}

/// `--no-debug` is a codegen choice, not just a clang flag: the IR loses
/// its `!llvm.dbg.*` metadata, so clang emits no DWARF for the Seq code
/// even though `-g` would be ignored for a `.ll` anyway.
#[test]
fn no_debug_strips_debug_metadata_from_the_ir() {
    let tmp = TempDir::new().expect("create tempdir");
    let src = tmp.path().join("hello.seq");
    fs::write(&src, HELLO_SOURCE).expect("write hello.seq");

    let mut irs = Vec::new();
    for (name, args) in [
        ("with", vec!["--keep-ir"]),
        ("without", vec!["--keep-ir", "--no-debug"]),
    ] {
        let bin = tmp.path().join(name);
        let output = Command::new(SEQC)
            .arg("build")
            .arg(&src)
            .arg("-o")
            .arg(&bin)
            .args(&args)
            .output()
            .expect("run seqc build");
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let run = Command::new(&bin).output().expect("run built binary");
        assert_eq!(String::from_utf8_lossy(&run.stdout), "Hello, World!\n");
        irs.push(fs::read_to_string(bin.with_extension("ll")).expect("kept IR"));
    }

    let [with, without] = [irs[0].as_str(), irs[1].as_str()];
    assert!(
        with.contains("!llvm.dbg.cu = !{"),
        "default IR has debug info"
    );
    assert!(with.contains("!DISubprogram(name: ") && with.contains("!DILocation("));
    for needle in ["!llvm.dbg.cu", "!DISubprogram", "!DILocation", "!dbg !"] {
        assert!(
            !without.contains(needle),
            "--no-debug IR still has {needle}"
        );
    }
}
