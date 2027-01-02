//! Parallel test compilation with sequential test execution.

use super::{FileTestResults, SkippedTest, TestRunner, collect_failure_block, sanitize_name};
use crate::compile_file_with_config;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;

static NEXT_TEST_ARTIFACT_ID: AtomicU64 = AtomicU64::new(0);

struct PreparedTest {
    path: PathBuf,
    wrapper_path: PathBuf,
    binary_path: PathBuf,
    test_names: Vec<String>,
    skipped: Vec<SkippedTest>,
}

enum Preparation {
    Ready(PreparedTest),
    Finished(FileTestResults),
}

impl TestRunner {
    /// Compile one file and execute its tests. The multi-file runner uses
    /// the same phases, but overlaps compilation across files.
    pub fn run_file(&self, path: &Path) -> FileTestResults {
        self.finish(self.prepare_file(path))
    }

    /// Compile files concurrently, then execute them sequentially in
    /// discovery order. Test binaries may share ports, files, or other
    /// process-global resources, so only compilation is parallelized.
    pub(super) fn run_files(&self, paths: &[PathBuf]) -> Vec<FileTestResults> {
        self.prepare_files(paths)
            .into_iter()
            .map(|preparation| self.finish(preparation))
            .collect()
    }

    fn finish(&self, preparation: Preparation) -> FileTestResults {
        match preparation {
            Preparation::Ready(prepared) => self.execute(prepared),
            Preparation::Finished(results) => results,
        }
    }

    fn prepare_files(&self, paths: &[PathBuf]) -> Vec<Preparation> {
        let worker_count = self.jobs.get().min(paths.len());
        if worker_count <= 1 {
            return paths.iter().map(|path| self.prepare_file(path)).collect();
        }

        let next = AtomicUsize::new(0);
        let results = Mutex::new(
            paths
                .iter()
                .map(|_| None)
                .collect::<Vec<Option<Preparation>>>(),
        );

        thread::scope(|scope| {
            for _ in 0..worker_count {
                let next = &next;
                let results = &results;
                scope.spawn(move || {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= paths.len() {
                            break;
                        }
                        let prepared = self.prepare_file(&paths[index]);
                        results.lock().expect("test compilation lock poisoned")[index] =
                            Some(prepared);
                    }
                });
            }
        });

        results
            .into_inner()
            .expect("test compilation lock poisoned")
            .into_iter()
            .map(|result| result.expect("test compilation result missing"))
            .collect()
    }

    fn prepare_file(&self, path: &Path) -> Preparation {
        let source = match fs::read_to_string(path) {
            Ok(source) => source,
            Err(error) => {
                return Preparation::Finished(FileTestResults::with_compile_error(
                    path,
                    format!("Failed to read file: {error}"),
                ));
            }
        };

        let (test_names, skipped, has_main) = match self.discover_test_functions(&source) {
            Ok(result) => result,
            Err(error) => {
                return Preparation::Finished(FileTestResults::with_compile_error(
                    path,
                    format!("Parse error: {error}"),
                ));
            }
        };

        if has_main || test_names.is_empty() {
            return Preparation::Finished(FileTestResults::no_tests(path, skipped));
        }

        let wrapper = test_wrapper(&source, &test_names);
        let artifact_id = NEXT_TEST_ARTIFACT_ID.fetch_add(1, Ordering::Relaxed);
        let file_id = sanitize_name(&path.to_string_lossy());
        let stem = format!(
            "seq_test_{}_{}_{}",
            std::process::id(),
            artifact_id,
            file_id
        );
        let wrapper_path = std::env::temp_dir().join(format!("{stem}.seq"));
        let binary_path = std::env::temp_dir().join(stem);

        if let Err(error) = fs::write(&wrapper_path, wrapper) {
            return Preparation::Finished(compile_error(
                path,
                format!("Failed to write temp file: {error}"),
                skipped,
            ));
        }

        if let Err(error) =
            compile_file_with_config(&wrapper_path, &binary_path, false, &self.config)
        {
            let _ = fs::remove_file(&wrapper_path);
            return Preparation::Finished(compile_error(
                path,
                format!("Compilation error: {error}"),
                skipped,
            ));
        }

        Preparation::Ready(PreparedTest {
            path: path.to_path_buf(),
            wrapper_path,
            binary_path,
            test_names,
            skipped,
        })
    }

    fn execute(&self, prepared: PreparedTest) -> FileTestResults {
        let PreparedTest {
            path,
            wrapper_path,
            binary_path,
            test_names,
            skipped,
        } = prepared;
        let output = Command::new(&binary_path).output();
        let _ = fs::remove_file(&wrapper_path);
        let _ = fs::remove_file(&binary_path);

        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let results = self.parse_test_output(&stdout, &test_names);

                if results.iter().all(|result| result.passed) && !output.status.success() {
                    return FileTestResults {
                        path,
                        tests: test_names
                            .iter()
                            .map(|name| super::TestResult {
                                name: name.clone(),
                                passed: false,
                                duration_ms: 0,
                                error_output: Some(format!("{stderr}{stdout}")),
                            })
                            .collect(),
                        skipped,
                        compile_error: None,
                    };
                }

                FileTestResults {
                    path,
                    tests: results,
                    skipped,
                    compile_error: None,
                }
            }
            Err(error) => compile_error(&path, format!("Failed to run tests: {error}"), skipped),
        }
    }

    fn parse_test_output(&self, output: &str, test_names: &[String]) -> Vec<super::TestResult> {
        test_names
            .iter()
            .map(|test_name| {
                let passed = output
                    .lines()
                    .any(|line| line.contains(test_name) && line.contains("... ok"));
                super::TestResult {
                    name: test_name.clone(),
                    passed,
                    duration_ms: 0,
                    error_output: if passed {
                        None
                    } else {
                        collect_failure_block(output, test_name)
                    },
                }
            })
            .collect()
    }
}

fn compile_error(path: &Path, error: String, skipped: Vec<SkippedTest>) -> FileTestResults {
    let mut results = FileTestResults::with_compile_error(path, error);
    results.skipped = skipped;
    results
}

fn test_wrapper(source: &str, test_names: &[String]) -> String {
    // Reassert the parser-discovered name after each test word so custom
    // test.init labels cannot detach test.finish from failure attribution.
    let mut test_calls = String::new();
    for test_name in test_names {
        test_calls.push_str(&format!(
            "  \"{0}\" test.init {0} \"{0}\" test.set-name test.finish\n",
            test_name
        ));
    }
    format!(
        r#"{}

: main ( -- )
{}  test.has-failures [ 1 os.exit ] [ ] if
;
"#,
        source, test_calls
    )
}
