//! Calling-convention rewriting is limited to internal functions whose uses are
//! direct, non-tail calls in the current module.

mod common;

use crate::common::{CppCompileBuilder, Language, ensure_plugin_built, fixture_path};

#[test]
fn test_fastcc_updates_only_safe_direct_call_sites() {
    ensure_plugin_built();
    let source = fixture_path("integration", "custom_calling_conv.c", Language::C);

    let executable = CppCompileBuilder::new(&source, "custom_calling_conv_runtime").compile();
    executable.assert_success();
    let output = executable.run();
    output.assert_success();
    assert_eq!(output.stdout().trim(), "internal=30 external=30 indirect=41");

    let ir = CppCompileBuilder::new(&source, "custom_calling_conv.ll")
        .arg("-S")
        .arg("-emit-llvm")
        .compile();
    ir.assert_success();
    let text = std::fs::read_to_string(&ir.binary_path).expect("LLVM IR should be readable");

    assert!(
        text.contains("define internal fastcc i32 @internal_add"),
        "eligible internal function should use fastcc:\n{text}"
    );
    assert!(
        text.contains("call fastcc i32 @internal_add"),
        "only the direct call to the transformed function should use fastcc:\n{text}"
    );
    assert!(
        text.contains("define dso_local i32 @external_multiply") || text.contains("define i32 @external_multiply"),
        "externally visible function must keep the C calling convention:\n{text}"
    );
    assert!(text.contains("call i32 @external_multiply("), "{text}");
    assert!(text.contains("call i32 %"), "expected a C ABI indirect call in {text}");
    assert!(
        text.contains("define internal i32 @address_taken_add"),
        "an address-taken function must keep the C calling convention:\n{text}"
    );
}

#[test]
fn exact_uses_and_annotation_precedence() {
    use common::{
        ObfuscationConfig, detect_llvm_config, llvm_tool_path, output_dir, output_with_watchdog_ref, plugin_path,
    };
    use std::{fmt::Write, process::Command};

    ensure_plugin_built();
    let dir = output_dir().join("custom-cc-uses");
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("input.ll");
    let opt = detect_llvm_config().map_or_else(|| "opt".into(), |c| llvm_tool_path(&c.prefix, "opt"));
    let mut ir = String::from(
        r#"
target triple = "aarch64-linux-android"
declare i32 @personality(...)
declare i32 @external(i32)
@exported_ptr = global ptr @escapes
@alias = alias i32 (i32), ptr @aliased

define internal i32 @eligible(i32 %x) {
  %y = call i32 @external(i32 %x)
  ret i32 %y
}
define private i32 @random(i32 %x) { ret i32 %x }
define internal i32 @escapes(i32 %x) { ret i32 %x }
define internal i32 @aliased(i32 %x) { ret i32 %x }
define internal i32 @self_arg(ptr %p) { ret i32 1 }
define internal i32 @variadic(i32 %x, ...) { ret i32 %x }
define internal i32 @mismatch(i32 %x) { ret i32 %x }
define internal i32 @incoming(i32 %x) { ret i32 %x }
define internal i32 @outgoing(i32 %x) {
  %y = musttail call i32 @incoming(i32 %x)
  ret i32 %y
}
define internal i32 @thunk_user(i32 %x) "thunk" { ret i32 %x }
define internal i32 @interrupt_user(i32 %x) "interrupt"="IRQ" { ret i32 %x }
define internal i32 @disabled(i32 %x) { ret i32 %x }
define internal i32 @legacy(i32 %x) { ret i32 %x }
define internal i32 @unselected(i32 %x) { ret i32 %x }
define internal i32 @ordinary(i32 %x) { ret i32 %x }
define internal coldcc i32 @existing(i32 %x) { ret i32 %x }

define i32 @caller(i32 %x) personality ptr @personality {
  call i32 @escapes(i32 %x)
  call i32 @aliased(i32 %x)
  call i32 @self_arg(ptr @self_arg)
  call i32 (i32, ...) @variadic(i32 %x, i32 2)
  call i32 @mismatch(i64 0)
  call i32 @mismatch(i32 %x)
  call i32 @outgoing(i32 %x)
  call i32 @incoming(i32 %x)
  call i32 @thunk_user(i32 %x)
  call i32 @interrupt_user(i32 %x)
  call i32 @disabled(i32 %x)
  call i32 @legacy(i32 %x)
  call i32 @unselected(i32 %x)
  call i32 @ordinary(i32 %x)
  call coldcc i32 @existing(i32 %x)
  call i32 @random(i32 %x)
  call i32 @random(i32 2)
  %y = call i32 @eligible(i32 %x)
  %z = invoke i32 @eligible(i32 %y) to label %ok unwind label %eh
ok:
  ret i32 %z
eh:
  %lp = landingpad {ptr, i32} cleanup
  resume {ptr, i32} %lp
}
"#,
    );
    let selections = [
        ("eligible", "+custom_cc,other=2"),
        ("random", "+random_calling_conv"),
        ("escapes", "+customcc"),
        ("aliased", "+customcc"),
        ("self_arg", "+customcc"),
        ("variadic", "+customcc"),
        ("mismatch", "+customcc"),
        ("incoming", "+customcc"),
        ("outgoing", "+customcc"),
        ("thunk_user", "+custom_cc"),
        ("interrupt_user", "+custom_cc"),
        ("disabled", "-custom_cc"),
        ("legacy", "custom_calling_conv"),
        ("unselected", "+customcc_suffix"),
        ("existing", "+customcc"),
    ];
    let mut rows = Vec::new();
    for (index, (name, annotation)) in selections.iter().enumerate() {
        writeln!(
            ir,
            "@a{index} = private constant [{} x i8] c\"{annotation}\\00\"",
            annotation.len() + 1
        )
        .unwrap();
        rows.push(format!("{{ptr, ptr}} {{ptr @{name}, ptr @a{index}}}"));
    }
    writeln!(
        ir,
        "@llvm.global.annotations = appending global [{} x {{ptr, ptr}}] [{}]",
        rows.len(),
        rows.join(", ")
    )
    .unwrap();
    std::fs::write(&source, ir).unwrap();
    for enabled in [true, false] {
        let mut cmd = Command::new(&opt);
        ObfuscationConfig::disabled().apply_to_command(&mut cmd);
        cmd.env_remove("AMICE_CONFIG_PATH")
            .env("AMICE_CUSTOM_CALLING_CONV", enabled.to_string())
            .env("AMICE_PASS_ORDER", "CustomCallingConv")
            .arg(format!("--load-pass-plugin={}", plugin_path().display()))
            .args(["-passes=default<O0>", "-verify-each", "-S"])
            .arg(&source)
            .args(["-o", "-"]);
        let output = output_with_watchdog_ref(&mut cmd);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let ir = String::from_utf8(output.stdout).unwrap();
        for expected in [
            "define internal fastcc i32 @eligible(",
            "call fastcc i32 @eligible(",
            "invoke fastcc i32 @eligible(",
            "call i32 @external(",
            "musttail call i32 @incoming(",
            "define internal coldcc i32 @existing(",
            "call coldcc i32 @existing(",
        ] {
            assert!(ir.contains(expected), "missing {expected} in {ir}");
        }
        let random_cc = if ir.contains("define private preserve_mostcc i32 @random(") {
            "preserve_mostcc"
        } else {
            "fastcc"
        };
        assert!(ir.contains(&format!("define private {random_cc} i32 @random(")));
        assert_eq!(ir.matches(&format!("call {random_cc} i32 @random(")).count(), 2);
        for name in [
            "escapes",
            "aliased",
            "self_arg",
            "variadic",
            "mismatch",
            "outgoing",
            "incoming",
            "thunk_user",
            "interrupt_user",
            "disabled",
            "unselected",
            "ordinary",
        ] {
            assert!(
                ir.contains(&format!("define internal i32 @{name}(")),
                "unexpected rewrite of {name} in {ir}"
            );
            assert!(!ir.contains(&format!("call fastcc i32 @{name}(")));
        }
        assert_eq!(ir.contains("define internal fastcc i32 @legacy("), enabled);
        assert_eq!(ir.contains("call fastcc i32 @legacy("), enabled);
    }
}

#[cfg(not(feature = "android-ndk"))]
#[test]
fn specialization_preserves_calling_convention() {
    ensure_plugin_built();
    let source = fixture_path("integration", "custom_calling_conv.c", Language::C);
    let ir = CppCompileBuilder::new(source, "custom_calling_conv_clone.ll")
        .config(common::ObfuscationConfig {
            clone_function: Some(true),
            ..common::ObfuscationConfig::disabled()
        })
        .arg("-S")
        .arg("-emit-llvm")
        .compile();
    ir.assert_success();
    let text = std::fs::read_to_string(ir.binary_path).unwrap();
    assert!(
        text.contains("define internal fastcc i32 @internal_add.specialized.amice("),
        "{text}"
    );
    assert!(
        text.contains("call fastcc i32 @internal_add.specialized.amice("),
        "{text}"
    );
}
