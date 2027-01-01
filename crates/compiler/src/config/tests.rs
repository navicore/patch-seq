#![allow(deprecated)]

use super::*;

#[test]
fn test_external_builtin_new() {
    let builtin = ExternalBuiltin::new("my-func", "runtime_my_func");
    assert_eq!(builtin.seq_name, "my-func");
    assert_eq!(builtin.symbol, "runtime_my_func");
    assert!(builtin.effect.is_none());
}

#[test]
fn test_config_builder() {
    let config = CompilerConfig::new()
        .with_builtin(ExternalBuiltin::new("func-a", "sym_a"))
        .with_builtin(ExternalBuiltin::new("func-b", "sym_b"))
        .with_library_path("/custom/lib")
        .with_library("myruntime");

    assert_eq!(config.external_builtins.len(), 2);
    assert_eq!(config.library_paths, vec!["/custom/lib"]);
    assert_eq!(config.libraries, vec!["myruntime"]);
}

#[test]
fn test_external_names() {
    let config = CompilerConfig::new()
        .with_builtin(ExternalBuiltin::new("func-a", "sym_a"))
        .with_builtin(ExternalBuiltin::new("func-b", "sym_b"));

    let names = config.external_names();
    assert_eq!(names, vec!["func-a", "func-b"]);
}

#[test]
fn test_symbol_validation_valid() {
    // Valid symbols: alphanumeric, underscores, periods
    let _ = ExternalBuiltin::new("test", "valid_symbol");
    let _ = ExternalBuiltin::new("test", "valid.symbol.123");
    let _ = ExternalBuiltin::new("test", "ValidCamelCase");
    let _ = ExternalBuiltin::new("test", "seq_actors_journal_append");
}

#[test]
#[should_panic(expected = "Invalid symbol name")]
fn test_symbol_validation_rejects_hyphen() {
    // Hyphens are not valid in LLVM symbols
    let _ = ExternalBuiltin::new("test", "invalid-symbol");
}

#[test]
#[should_panic(expected = "Invalid symbol name")]
fn test_symbol_validation_rejects_at() {
    // @ could be used for LLVM IR injection
    let _ = ExternalBuiltin::new("test", "@malicious");
}

#[test]
#[should_panic(expected = "Invalid symbol name")]
fn test_symbol_validation_rejects_empty() {
    let _ = ExternalBuiltin::new("test", "");
}

#[test]
fn test_optimization_level_clang_flags() {
    use OptimizationLevel::{O0, O1, O2, O3, Os, Oz};
    assert_eq!(O0.clang_flag(), "-O0");
    assert_eq!(O1.clang_flag(), "-O1");
    assert_eq!(O2.clang_flag(), "-O2");
    assert_eq!(O3.clang_flag(), "-O3");
    assert_eq!(Os.clang_flag(), "-Os");
    assert_eq!(Oz.clang_flag(), "-Oz");
    // The default `seqc build` must stay -O3 -g (issue #637 acceptance).
    assert_eq!(OptimizationLevel::default(), O3);
}

#[test]
fn test_debug_info_defaults_on() {
    assert!(CompilerConfig::default().debug_info);
    assert!(!CompilerConfig::new().with_debug_info(false).debug_info);
}
