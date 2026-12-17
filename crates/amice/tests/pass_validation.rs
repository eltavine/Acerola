//! Exercise transactions in the actual LLVM pipeline and run the resulting IR.
mod common;
use common::{
    clang_compiler_path, detect_llvm_config, ensure_plugin_built, llvm_tool_path, output_dir, output_with_watchdog_ref,
    plugin_path,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn checked(cmd: &mut Command) -> Output {
    let out = output_with_watchdog_ref(cmd);
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn opt_command(dir: &Path, ir: &str, order: &str) -> Command {
    ensure_plugin_built();
    fs::create_dir_all(dir).unwrap();
    let src = dir.join("original.ll");
    let dst = dir.join("checked.ll");
    fs::write(&src, ir).unwrap();
    let opt = detect_llvm_config().map_or_else(|| "opt".into(), |c| llvm_tool_path(&c.prefix, "opt"));
    let mut command = Command::new(opt);
    command
        .env_remove("AMICE_VALIDATION_POLICY")
        .env_remove("AMICE_CONFIG_PATH")
        .env("AMICE_PASS_ORDER", order)
        .env("AMICE_LOWER_SWITCH", "true")
        .env("AMICE_LOWER_SWITCH_WITH_DUMMY_CODE", "false")
        .env("AMICE_MBA", "true")
        .env("AMICE_MBA_FLOAT_REGIONS", "false")
        .env("AMICE_STRING_ENCRYPTION", "true")
        .env("AMICE_STRING_DECRYPT_TIMING", "lazy")
        .env("AMICE_STRING_ALGORITHM", "xor")
        .env("AMICE_STRING_STACK_ALLOC", "false")
        .env("RUST_LOG", "amice::validation=debug")
        .arg(format!("-load-pass-plugin={}", plugin_path().display()))
        .args(["-passes=default<O0>", "-verify-each", "-S"])
        .arg(src)
        .arg("-o")
        .arg(&dst);
    command
}

fn transform(dir: &Path, ir: &str, order: &str) -> (PathBuf, String) {
    let dst = dir.join("checked.ll");
    let output = checked(&mut opt_command(dir, ir, order));
    (dst, String::from_utf8(output.stderr).unwrap())
}

const LATE_FAILURE: &str = r#"
@.str = private constant [3 x i8] c"ok\00"
@bad = private constant [3 x i8] c"=x\00"
@llvm.global.annotations = appending global [1 x {ptr, ptr}] [{ptr, ptr} {ptr @late, ptr @bad}]
define i8 @early(i8 %v) {
  switch i8 %v, label %other [i8 4, label %match]
match:
  ret i8 7
other:
  ret i8 %v
}
define ptr @late() { ret ptr @.str }
"#;

#[test]
fn late_failure_rolls_back_earlier_functions_and_pipeline_continues() {
    let dir = output_dir().join("validation-rollback");
    let (path, log) = transform(&dir, LATE_FAILURE, "LowerSwitch,StringEncryption");
    let text = fs::read_to_string(path).unwrap();
    assert!(
        log.contains("(LowerSwitch) transaction rolled back") && log.contains("Empty key name"),
        "{log}"
    );
    assert!(
        text.contains("switch i8") && !text.contains("lower_switch_branch"),
        "{text}"
    );
    assert!(
        log.contains("(StringEncryption) pass done") && text.contains("@dec_flag_"),
        "{log}\n{text}"
    );
}

#[test]
fn verified_integer_and_control_flow_match_native_execution() {
    let dir = output_dir().join("validation-semantics");
    let (path, log) = transform(
        &dir,
        r#"
define zeroext i8 @sum(i8 zeroext %x, i8 zeroext %y) {
  %s = add i8 %x, %y
  ret i8 %s
}
define zeroext i8 @choose(i8 zeroext %x) {
  switch i8 %x, label %other [i8 4, label %yes]
yes:
  ret i8 3
other:
  ret i8 %x
}
define i32 @update(ptr %p, i32 %n) {
  %old = atomicrmw add ptr %p, i32 %n seq_cst, align 4
  %new = xor i32 %old, %n
  ret i32 %new
}
"#,
        "LowerSwitch,Mba",
    );
    let ir = fs::read_to_string(&path).unwrap();
    assert!(
        ir.contains("amice.mba.done") && !ir.contains("switch i8") && ir.contains("atomicrmw add"),
        "{ir}"
    );
    assert!(
        !log.contains("rolled back") && log.matches("exhaustive: 1").count() == 2,
        "{log}"
    );
    let driver = dir.join("driver.c");
    fs::write(
        &driver,
        r#"
#include <stdio.h>
#include <stdint.h>
extern uint8_t sum(uint8_t, uint8_t), choose(uint8_t);
extern uint32_t update(uint32_t *, uint32_t);
int main(void) {
    uint32_t state = 0xffffffffu;
    for (unsigned x = 0; x < 256; ++x) {
        if (choose(x) != (x == 4 ? 3 : x)) return 1;
        for (unsigned y = 0; y < 256; ++y) {
            if (sum(x, y) != (uint8_t)(x + y)) return 2;
            uint32_t old = state;
            if (update(&state, x + y) != (old ^ (x + y)) || state != old + x + y) return 3;
        }
    }
    printf("%u\n", (unsigned)state);
    return 0;
}
"#,
    )
    .unwrap();
    for level in ["-O0", "-O2"] {
        let execute = |input: &Path| {
            let exe = input.with_extension(format!("{level}{}", std::env::consts::EXE_SUFFIX));
            checked(
                Command::new(clang_compiler_path(false))
                    .arg(level)
                    .arg(&driver)
                    .arg(input)
                    .arg("-o")
                    .arg(&exe),
            );
            checked(&mut Command::new(exe))
        };
        let baseline = execute(&dir.join("original.ll"));
        let actual = execute(&path);
        assert_eq!(baseline.stdout, actual.stdout);
        assert_eq!(baseline.stderr, actual.stderr);
    }
}

#[test]
fn strict_mode_reports_rollback_to_llvm() {
    let dir = output_dir().join("validation-error");
    let mut command = opt_command(&dir, LATE_FAILURE, "LowerSwitch");
    let output = output_with_watchdog_ref(command.env("AMICE_VALIDATION_POLICY", "error"));
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && log.contains("error: (LowerSwitch) transaction rolled back"),
        "{log}"
    );
}

#[test]
fn no_switch_preserves_analyses_without_committing() {
    let dir = output_dir().join("validation-noop");
    let (ir, log) = transform(&dir, "define i8 @keep(i8 %v) { ret i8 %v }", "LowerSwitch");
    assert!(fs::read_to_string(ir).unwrap().contains("ret i8 %v"));
    assert!(!log.contains("pass done") && !log.contains("rolled back"), "{log}");
}
