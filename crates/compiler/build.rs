//! Build script for seq-compiler
//!
//! Locates the seq-runtime static library so it can be embedded into the compiler.

// The build script consumes libseq_runtime.a below rather than calling the
// crate. Make the intentional build dependency visible to Cargo's analysis.
#[cfg(feature = "seq-runtime")]
use seq_runtime as _;

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    // When building for docs.rs, skip runtime embedding entirely
    // docs.rs sets DOCS_RS=1 in the environment
    if env::var("DOCS_RS").is_ok() {
        // Set a dummy path - lib.rs will use cfg(docsrs) to skip include_bytes
        println!("cargo:rustc-env=SEQ_RUNTIME_LIB_PATH=/dev/null");
        return;
    }

    // Verify that seq-runtime version matches compiler version
    verify_runtime_version();

    // Rerun verification if Cargo.toml changes
    println!("cargo:rerun-if-changed=Cargo.toml");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    // We need to find libseq_runtime.a in:
    // target/<profile>/libseq_runtime.a or target/<profile>/deps/libseq_runtime-xxx.a
    // Cargo 1.100 changed OUT_DIR from target/<profile>/build/<pkg>-<hash>/out
    // to target/<profile>/build/<pkg>/<hash>/out, so locate the profile
    // directory by name instead of assuming a fixed number of ancestors.
    let profile = env::var("PROFILE").expect("PROFILE not set by Cargo");
    let target_dir = out_dir
        .ancestors()
        .find(|path| path.file_name().and_then(|name| name.to_str()) == Some(profile.as_str()))
        .expect("Could not find profile directory in OUT_DIR");

    // Try to find libseq_runtime.a
    let direct_lib = target_dir.join("libseq_runtime.a");

    let deps_dir = target_dir.join("deps");
    let build_dir = target_dir.join("build/seq-runtime");
    let runtime_lib = if direct_lib.exists() {
        direct_lib
    } else {
        find_runtime_in_deps(&deps_dir)
            .or_else(|| find_runtime_in_build_output(&build_dir))
            .unwrap_or_else(|| {
                panic!(
                    "Runtime library not found.\n\
                     Looked in: {}\n\
                     And deps: {}\n\
                     And build output: {}\n\
                     OUT_DIR was: {}",
                    direct_lib.display(),
                    deps_dir.display(),
                    build_dir.display(),
                    out_dir.display()
                )
            })
    };

    // Set environment variable for include_bytes! in lib.rs
    println!(
        "cargo:rustc-env=SEQ_RUNTIME_LIB_PATH={}",
        runtime_lib.display()
    );

    // Base runtime archive (no optional capabilities) for capability-
    // scoped linking — see docs/design/RUNTIME_CAPABILITY_LINKING.md.
    // Built by `just build-runtime-base` into target/runtime-base/ (a
    // separate target dir: cargo would otherwise clobber the full
    // archive, which shares the libseq_runtime.a name). Falls back to
    // the full archive when absent so standalone `cargo build` still
    // works (selection then degrades to always-full).
    let base_lib = target_dir
        .parent()
        .map(|t| t.join("runtime-base/release/libseq_runtime.a"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| {
            println!(
                "cargo:warning=base runtime archive not found (run: just build-runtime-base); embedding full archive for both variants"
            );
            runtime_lib.clone()
        });
    println!(
        "cargo:rustc-env=SEQ_RUNTIME_BASE_LIB_PATH={}",
        base_lib.display()
    );

    // Rerun if the runtime library changes
    println!("cargo:rerun-if-changed={}", runtime_lib.display());
    println!("cargo:rerun-if-changed={}", base_lib.display());
}

fn find_runtime_in_deps(deps_dir: &PathBuf) -> Option<PathBuf> {
    if !deps_dir.exists() {
        return None;
    }

    fs::read_dir(deps_dir).ok()?.find_map(|entry| {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with("libseq_runtime") && name_str.ends_with(".a") {
            Some(entry.path())
        } else {
            None
        }
    })
}

// Cargo 1.100 places static libraries produced by build dependencies in
// build/<pkg>/<hash>/out rather than the profile's deps directory.
fn find_runtime_in_build_output(build_dir: &PathBuf) -> Option<PathBuf> {
    fs::read_dir(build_dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path().join("out"))
        .filter_map(|out_dir| find_runtime_in_deps(&out_dir))
        .max_by_key(|path| {
            fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
        })
}

/// Verify that the seq-runtime version matches the seq-compiler version
/// by parsing the Cargo.toml files using a proper TOML parser
fn verify_runtime_version() {
    let compiler_version = env!("CARGO_PKG_VERSION");

    // Read and parse the compiler's Cargo.toml
    let cargo_toml_content =
        fs::read_to_string("Cargo.toml").expect("Failed to read compiler/Cargo.toml");

    let cargo_toml: toml::Value =
        toml::from_str(&cargo_toml_content).expect("Failed to parse Cargo.toml");

    // Extract the seq-runtime version from build-dependencies
    let runtime_version = cargo_toml
        .get("build-dependencies")
        .and_then(|deps| deps.get("seq-runtime"))
        .and_then(|dep| {
            // Handle both inline table and string formats
            match dep {
                toml::Value::Table(t) => t.get("version").and_then(|v| v.as_str()),
                toml::Value::String(s) => Some(s.as_str()),
                _ => None,
            }
        })
        .expect("Could not find seq-runtime version in Cargo.toml");

    // Remove the '=' prefix from exact version requirement
    let runtime_version = runtime_version.trim_start_matches('=');

    if compiler_version != runtime_version {
        panic!(
            "\n\n\
            ╔══════════════════════════════════════════════════════════════╗\n\
            ║ VERSION MISMATCH ERROR                                       ║\n\
            ╠══════════════════════════════════════════════════════════════╣\n\
            ║ seq-compiler version: {:<39}║\n\
            ║ seq-runtime version:  {:<39}║\n\
            ║                                                              ║\n\
            ║ The embedded runtime MUST match the compiler version.       ║\n\
            ║ This ensures published crates.io packages are trustworthy.  ║\n\
            ║                                                              ║\n\
            ║ Update compiler/Cargo.toml to pin seq-runtime to:           ║\n\
            ║ version = \"={:<46}║\n\
            ╚══════════════════════════════════════════════════════════════╝\n",
            compiler_version, runtime_version, compiler_version
        );
    }
}
