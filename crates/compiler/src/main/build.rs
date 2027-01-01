//! `seqc build` subcommand: compile a .seq file to an executable.
//!
//! Build progress (elapsed per phase, IR size, the exact clang command)
//! goes to stderr as it happens; stdout carries only the result lines, so
//! piped and scripted use is unaffected. See docs/design/COMPILE_TIME.md §3.

use clap::ValueEnum;
use seqc::OptimizationLevel;
use std::path::{Path, PathBuf};
use std::process;

/// `-O<LEVEL>` for `seqc build`, passed through to clang. Mirrors the
/// library's `OptimizationLevel` so the library stays free of clap.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum OptLevel {
    /// No optimization: fastest compile — the dev loop for large programs
    #[value(name = "0")]
    O0,
    /// Basic optimizations
    #[value(name = "1")]
    O1,
    /// Moderate optimizations
    #[value(name = "2")]
    O2,
    /// Aggressive optimization (default)
    #[value(name = "3")]
    O3,
    /// Optimize for size
    #[value(name = "s")]
    Os,
    /// Optimize aggressively for size
    #[value(name = "z")]
    Oz,
}

impl From<OptLevel> for OptimizationLevel {
    fn from(level: OptLevel) -> Self {
        match level {
            OptLevel::O0 => OptimizationLevel::O0,
            OptLevel::O1 => OptimizationLevel::O1,
            OptLevel::O2 => OptimizationLevel::O2,
            OptLevel::O3 => OptimizationLevel::O3,
            OptLevel::Os => OptimizationLevel::Os,
            OptLevel::Oz => OptimizationLevel::Oz,
        }
    }
}

/// Everything `seqc build` can vary besides the input and output paths.
/// Mirrors the clap subcommand's flags; see `main.rs`. No `Default`: the
/// defaults live in clap (e.g. debug info is on unless `--no-debug`).
#[derive(Debug)]
pub(crate) struct BuildOptions {
    /// Keep the intermediate `.ll` next to the output.
    pub keep_ir: bool,
    /// External FFI manifest files to load.
    pub ffi_manifests: Vec<PathBuf>,
    /// Pure inline test mode: bypass the scheduler, return the top of stack.
    pub pure_inline: bool,
    /// Bake per-word atomic call counters into the binary.
    pub instrument: bool,
    /// `None` disables loop lowering; `Some(n)` enables it with a yield
    /// every `n` iterations. `n` must be a power of two.
    pub loop_opt_cadence: Option<u32>,
    /// `None` keeps the default (`-O3`).
    pub opt_level: Option<OptLevel>,
    /// Whether to emit debug info. The caller resolves `-g` / `--no-debug`
    /// (the last one on the command line wins); default on.
    pub debug_info: bool,
}

pub(crate) fn run_build(input: &Path, output: &Path, opts: BuildOptions) {
    let BuildOptions {
        keep_ir,
        ffi_manifests,
        pure_inline,
        instrument,
        loop_opt_cadence,
        opt_level,
        debug_info,
    } = opts;

    // Build config with external FFI manifests
    let mut config = if ffi_manifests.is_empty() {
        seqc::CompilerConfig::default()
    } else {
        seqc::CompilerConfig::new().with_ffi_manifests(ffi_manifests.iter().cloned())
    };

    // clang -O<LEVEL>; default unchanged
    if let Some(level) = opt_level {
        config.optimization_level = level.into();
    }
    config.debug_info = debug_info;

    // Enable pure inline test mode if requested
    config.pure_inline_test = pure_inline;

    // Enable per-word instrumentation if requested
    config.instrument = instrument;

    // Enable loop lowering if requested. The yield cadence must be a power of
    // two (it is used as an AND mask); default 1024.
    if let Some(cadence) = loop_opt_cadence {
        if cadence == 0 || !cadence.is_power_of_two() {
            eprintln!(
                "Error: --loop-yield-cadence must be a power of two, got {}",
                cadence
            );
            process::exit(1);
        }
        config.loop_opt = true;
        config.loop_yield_cadence = cadence;
    }

    match seqc::compile_file_with_progress(
        input,
        output,
        keep_ir,
        &config,
        seqc::progress::report_to_stderr,
    ) {
        Ok(_) => {
            println!("Compiled {} -> {}", input.display(), output.display());

            if keep_ir {
                let ir_path = output.with_extension("ll");
                if ir_path.exists() {
                    println!("IR saved to {}", ir_path.display());
                }
            }
        }
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}
