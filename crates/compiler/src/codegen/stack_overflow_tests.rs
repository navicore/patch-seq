//! Codegen for stack-overflow safety (issue #642,
//! docs/design/done/STACK_OVERFLOW.md): every `define` carries the stack-probe
//! attribute, and `@seq_word_table` names every Seq-emitted function for the
//! runtime's diagnostic.

use crate::compile_to_ir;
use crate::compile_to_ir_with_config;
use crate::config::CompilerConfig;

const SOURCE: &str = ": countdown ( Int -- Int ) \
  dup 0 i.= [ ] [ 1 i.- countdown int->string string->int drop 1 i.+ ] if ; \
: twice ( Int -- Int ) [ 2 i.* ] call ; \
: main ( -- Int ) 5 twice int->string io.write-line 0 ; ";

const PROBE: &str = "\"probe-stack\"=\"inline-asm\"";

fn defines(ir: &str) -> Vec<&str> {
    ir.lines().filter(|l| l.starts_with("define ")).collect()
}

/// The rows of `@seq_word_table`, as emitted: the lines inside the
/// `[ ... ]` that follows the size (`[N x { ptr, ptr }] [`).
fn table_rows(ir: &str) -> Vec<&str> {
    let start = ir.find("@seq_word_table = ").expect("no word table");
    let body = ir[start..].split('[').nth(2).expect("no rows");
    body.split(']')
        .next()
        .expect("unterminated table")
        .lines()
        .filter(|l| l.contains("{ ptr, ptr }"))
        .collect()
}

#[test]
fn every_define_probes_the_stack() {
    let ir = compile_to_ir(SOURCE).unwrap();
    let defines = defines(&ir);
    // countdown, twice, quotation impl + wrapper, seq_main, main, sentinel.
    assert!(
        defines.len() >= 7,
        "expected every Seq function plus the sentinel, got:\n{defines:#?}"
    );
    for define in &defines {
        assert!(
            define.contains(PROBE),
            "define without the stack-probe attribute: {define}"
        );
    }
}

#[test]
fn word_table_names_every_seq_function_and_closes_with_the_sentinel() {
    let ir = compile_to_ir(SOURCE).unwrap();
    let rows = table_rows(&ir);
    let last = rows.last().copied().unwrap();
    assert!(
        last.contains("ptr @seq_word_table_end, ptr @seq_word_name_0"),
        "sentinel row must be last and carry the empty name (index 0): {last}"
    );
    for symbol in [
        "@seq_countdown,",
        "@seq_twice,",
        "@seq_main,",
        "@seq_quot_0_impl,",
        "@seq_quot_0,",
    ] {
        assert!(
            rows.iter().any(|r| r.contains(&format!("ptr {symbol}"))),
            "no row for {symbol} in:\n{rows:#?}"
        );
    }
    // Every row points at a defined name string.
    for row in &rows {
        let name = row.split("ptr @seq_word_name_").nth(1).unwrap();
        let name = name.trim_end_matches(['}', ' ', ',']);
        assert!(
            ir.contains(&format!("@seq_word_name_{name} = ")),
            "row references undefined name string: {row}"
        );
    }
}

#[test]
fn main_registers_the_table_with_the_runtime_before_the_first_strand() {
    let ir = compile_to_ir(SOURCE).unwrap();
    assert!(ir.contains("declare void @patch_seq_stack_overflow_init(ptr, i64)"));

    let main = ir.split("define i32 @main").nth(1).unwrap();
    let scheduler_init = main
        .find("patch_seq_scheduler_init")
        .expect("scheduler init");
    let table_init = main
        .find("patch_seq_stack_overflow_init(ptr @seq_word_table, i64 ")
        .expect("table init");
    assert!(
        scheduler_init < table_init,
        "table must be registered after scheduler init, before spawn"
    );

    // The count the runtime receives is the number of rows, sentinel included.
    let n: usize = main[table_init..]
        .split("i64 ")
        .nth(1)
        .unwrap()
        .split(')')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(n, table_rows(&ir).len());
}

#[test]
fn instrument_shares_the_name_strings_with_the_table() {
    let plain = compile_to_ir(SOURCE).unwrap();
    let instrumented = compile_to_ir_with_config(
        SOURCE,
        &CompilerConfig {
            instrument: true,
            ..Default::default()
        },
    )
    .unwrap();

    let count = |ir: &str| {
        ir.lines()
            .filter(|l| l.starts_with("@seq_word_name_") && l.contains(" = private constant"))
            .count()
    };
    // "", countdown, twice, main, seq_quot_0 — each defined exactly once,
    // with or without the counters array pointing at them too.
    assert_eq!(count(&plain), 5, "{plain}");
    assert_eq!(count(&instrumented), count(&plain));
    assert!(instrumented.contains("@seq_word_names = private constant [3 x ptr] ["));
    assert!(instrumented.contains("@seq_word_table = private constant"));
}
