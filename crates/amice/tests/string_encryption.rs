//! Integration tests for string encryption obfuscation.
//!
//! Tests various string encryption configurations:
//! - XOR vs SIMD XOR algorithms
//! - Lazy vs Global decryption timing
//! - Stack copies vs in-place decryption
//! - Multiple encryption passes

mod common;

use crate::common::Language;
use common::{CppCompileBuilder, ObfuscationConfig, ensure_plugin_built, fixture_path};

/// Expected output for const_strings.c test
fn expected_const_strings_output() -> Vec<&'static str> {
    vec![
        "test1 (bytes): 68 65 6C 6C 6F 00 00 39 05",
        "test1 string: hello",
        "test1 int: 1337",
        "test2 (bytes): 68 65 6C 6C 6F 00 00 39 05 00 00",
        "test2 string: hello",
        "test2 int: 1337",
        "p1: (nil)",
        // "p2: 0x..." - dynamic pointer, just check prefix
        "1pu: corld",
        "1pu: World",
        "Xello world1",
        "Xello world2",
        "Hello world3",
        // "This is a literal. 0x..." - dynamic pointer
    ]
}

fn check_const_strings_output(lines: &[String]) {
    let expected = expected_const_strings_output();

    assert!(lines.len() >= 14, "Expected at least 14 lines, got {}", lines.len());

    // Check exact matches
    assert_eq!(lines[0], expected[0], "Line 0 mismatch");
    assert_eq!(lines[1], expected[1], "Line 1 mismatch");
    assert_eq!(lines[2], expected[2], "Line 2 mismatch");
    assert_eq!(lines[3], expected[3], "Line 3 mismatch");
    assert_eq!(lines[4], expected[4], "Line 4 mismatch");
    assert_eq!(lines[5], expected[5], "Line 5 mismatch");
    assert!(
        lines[6] == expected[6] || lines[6] == "p1: 0x0",
        "Line 6 mismatch: expected null pointer formatting, got '{}'",
        lines[6]
    );
    // Line 7 is p2 pointer - just check prefix
    assert!(lines[7].starts_with("p2: 0x"), "Line 7 should start with 'p2: 0x'");
    assert_eq!(lines[8], expected[7], "Line 8 mismatch");
    assert_eq!(lines[9], expected[8], "Line 9 mismatch");
    assert_eq!(lines[10], expected[9], "Line 10 mismatch");
    assert_eq!(lines[11], expected[10], "Line 11 mismatch");
    assert_eq!(lines[12], expected[11], "Line 12 mismatch");
    // Lines 13-14 are literal pointers - just check prefix
    assert!(lines[13].starts_with("This is a literal. 0x"), "Line 13 mismatch");
    assert!(lines[14].starts_with("This is a literal. 0x"), "Line 14 mismatch");
}

fn string_config_lazy_xor() -> ObfuscationConfig {
    ObfuscationConfig {
        string_encryption: Some(true),
        string_algorithm: Some("xor".to_string()),
        string_decrypt_timing: Some("lazy".to_string()),
        ..ObfuscationConfig::disabled()
    }
}

fn string_config_lazy_xor_stack() -> ObfuscationConfig {
    ObfuscationConfig {
        string_encryption: Some(true),
        string_algorithm: Some("xor".to_string()),
        string_decrypt_timing: Some("lazy".to_string()),
        string_stack_alloc: Some(true),
        ..ObfuscationConfig::disabled()
    }
}

fn string_config_global_xor() -> ObfuscationConfig {
    ObfuscationConfig {
        string_encryption: Some(true),
        string_algorithm: Some("xor".to_string()),
        string_decrypt_timing: Some("global".to_string()),
        ..ObfuscationConfig::disabled()
    }
}

fn string_config_lazy_simd_xor() -> ObfuscationConfig {
    ObfuscationConfig {
        string_encryption: Some(true),
        string_algorithm: Some("simd_xor".to_string()),
        string_decrypt_timing: Some("lazy".to_string()),
        ..ObfuscationConfig::disabled()
    }
}

fn string_config_global_simd_xor() -> ObfuscationConfig {
    ObfuscationConfig {
        string_encryption: Some(true),
        string_algorithm: Some("simd_xor".to_string()),
        string_decrypt_timing: Some("global".to_string()),
        ..ObfuscationConfig::disabled()
    }
}

#[test]
fn test_const_strings_lazy_xor() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "const_strings.c", Language::C),
        "const_strings_lazy_xor",
    )
    .config(string_config_lazy_xor())
    .compile();

    result.assert_success();
    let run = result.run();
    run.assert_success();

    let lines = run.stdout_lines();
    check_const_strings_output(&lines);
}

#[test]
fn test_const_strings_lazy_xor_stack() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "const_strings.c", Language::C),
        "const_strings_lazy_xor_stack",
    )
    .config(string_config_lazy_xor_stack())
    .compile();

    result.assert_success();
    let run = result.run();
    run.assert_success();

    let lines = run.stdout_lines();
    check_const_strings_output(&lines);
}

#[test]
fn test_const_strings_global_xor() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "const_strings.c", Language::C),
        "const_strings_global_xor",
    )
    .config(string_config_global_xor())
    .optimization("O2")
    .compile();

    result.assert_success();
    let binary = std::fs::read(&result.binary_path).expect("failed to read protected binary");
    assert!(
        !binary
            .windows(b"This is a literal.".len())
            .any(|value| value == b"This is a literal."),
        "O2 restored a plaintext initializer for XOR global decryption"
    );
    let run = result.run();
    run.assert_success();

    let lines = run.stdout_lines();
    check_const_strings_output(&lines);
}

#[test]
fn test_constant_aggregate_string_uses_fall_back_without_errors() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "constant_aggregate.cpp", Language::Cpp),
        "constant_aggregate_lazy_xor",
    )
    .config(string_config_lazy_xor())
    .optimization("O2")
    .compile();

    result.assert_success();
    assert!(
        !result.stderr().contains("unexpected StructValue user"),
        "constant aggregates should use the global fallback, not emit errors: {}",
        result.stderr()
    );
    let binary = std::fs::read(&result.binary_path).expect("failed to read protected binary");
    assert!(
        !binary
            .windows(b"AMICE_AGGREGATE_SECRET_ALPHA".len())
            .any(|value| value == b"AMICE_AGGREGATE_SECRET_ALPHA"),
        "constant aggregate marker remained in plaintext"
    );

    let run = result.run();
    run.assert_success();
    assert_eq!(
        run.stdout_lines(),
        ["AMICE_AGGREGATE_SECRET_ALPHA", "AMICE_AGGREGATE_SECRET_BETA"]
    );
}

#[test]
fn test_const_strings_lazy_simd_xor() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "const_strings.c", Language::C),
        "const_strings_lazy_simd_xor",
    )
    .config(string_config_lazy_simd_xor())
    .compile();

    result.assert_success();
    let run = result.run();
    run.assert_success();

    let lines = run.stdout_lines();
    check_const_strings_output(&lines);
}

#[test]
fn test_const_strings_global_simd_xor() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "const_strings.c", Language::C),
        "const_strings_global_simd_xor",
    )
    .config(string_config_global_simd_xor())
    .compile();

    result.assert_success();
    let run = result.run();
    run.assert_success();

    let lines = run.stdout_lines();
    check_const_strings_output(&lines);
}

fn wide_strings_code_unit_lines() -> [String; 3] {
    // Mirrors wide_strings.c: every code unit is printed as "%04x " by the
    // fixture, so the expected output is independent of wchar_t's width.
    // The fixture prints one "%04x " per code unit; stdout_lines trims the
    // trailing space of each line.
    let line = |text: &str| -> String {
        text.chars()
            .map(|c| format!("{:04x}", u32::from(c)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    [line("Amice16\u{4F60}"), line("Amice32\u{4F60}"), line("AmiceWide")]
}

fn check_wide_strings_output(lines: &[String]) {
    let expected = wide_strings_code_unit_lines();
    assert_eq!(lines.len(), 3, "expected 3 lines, got {}: {:?}", lines.len(), lines);
    assert_eq!(lines[0], expected[0], "UTF-16 line mismatch");
    assert_eq!(lines[1], expected[1], "UTF-32 line mismatch");
    assert_eq!(lines[2], expected[2], "wchar_t line mismatch");
}

/// The encrypted globals must not keep the UTF-16LE / UTF-32LE plaintext bytes
/// of the wide literals.
fn check_wide_strings_plaintext_absent(binary: &[u8]) {
    for (label, needle) in [
        ("UTF-16", utf16_le_bytes("Amice16\u{4F60}")),
        ("UTF-32", utf32_le_bytes("Amice32\u{4F60}")),
    ] {
        assert!(
            !binary.windows(needle.len()).any(|window| window == needle),
            "{label} literal remained in plaintext"
        );
    }
}

fn utf16_le_bytes(value: &str) -> Vec<u8> {
    value.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn utf32_le_bytes(value: &str) -> Vec<u8> {
    value.chars().flat_map(|c| u32::from(c).to_le_bytes()).collect()
}

fn wide_string_config(timing: &str, algorithm: &str) -> ObfuscationConfig {
    ObfuscationConfig {
        string_encryption: Some(true),
        string_algorithm: Some(algorithm.to_string()),
        string_decrypt_timing: Some(timing.to_string()),
        // Clang names wide literals ".str" on Itanium targets but uses MSVC
        // decorations elsewhere, so the ".str" name filter must be off.
        string_only_llvm_string: Some(false),
        ..ObfuscationConfig::disabled()
    }
}

#[test]
fn test_wide_strings_lazy_xor() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "wide_strings.c", Language::C),
        "wide_strings_lazy_xor",
    )
    .config(wide_string_config("lazy", "xor"))
    .compile();

    result.assert_success();
    let run = result.run();
    run.assert_success();

    check_wide_strings_output(&run.stdout_lines());
}

#[test]
fn test_wide_strings_global_xor() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "wide_strings.c", Language::C),
        "wide_strings_global_xor",
    )
    .config(wide_string_config("global", "xor"))
    .optimization("O2")
    .compile();

    result.assert_success();
    let binary = std::fs::read(&result.binary_path).expect("failed to read protected binary");
    check_wide_strings_plaintext_absent(&binary);

    let run = result.run();
    run.assert_success();
    check_wide_strings_output(&run.stdout_lines());
}

#[test]
fn test_wide_strings_lazy_simd_xor() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "wide_strings.c", Language::C),
        "wide_strings_lazy_simd_xor",
    )
    .config(wide_string_config("lazy", "simd_xor"))
    .compile();

    result.assert_success();
    let run = result.run();
    run.assert_success();

    check_wide_strings_output(&run.stdout_lines());
}

#[test]
fn test_wide_strings_global_simd_xor() {
    ensure_plugin_built();

    let result = CppCompileBuilder::new(
        fixture_path("string_encryption", "wide_strings.c", Language::C),
        "wide_strings_global_simd_xor",
    )
    .config(wide_string_config("global", "simd_xor"))
    .optimization("O2")
    .compile();

    result.assert_success();
    let binary = std::fs::read(&result.binary_path).expect("failed to read protected binary");
    check_wide_strings_plaintext_absent(&binary);

    let run = result.run();
    run.assert_success();
    check_wide_strings_output(&run.stdout_lines());
}

#[test]
fn test_lazy_first_decryption_is_thread_safe_for_xor_algorithms() {
    ensure_plugin_built();
    let source = fixture_path("string_encryption", "lazy_first_access_threads.cpp", Language::Cpp);

    for algorithm in ["xor", "simd_xor"] {
        for (stack, inline, opt) in [(false, false, "O0"), (true, false, "O0"), (false, true, "O2")] {
            let name = format!("lazy_first_access_threads_{algorithm}_{stack}_{opt}");
            let config = ObfuscationConfig {
                string_encryption: Some(true),
                string_only_llvm_string: Some(!cfg!(target_env = "msvc")),
                string_algorithm: Some(algorithm.into()),
                string_decrypt_timing: Some("lazy".into()),
                string_stack_alloc: Some(stack),
                string_inline_decrypt_fn: Some(inline),
                ..ObfuscationConfig::disabled()
            };
            let build = |output: &str| {
                let cmd = CppCompileBuilder::new(&source, output)
                    .config(config.clone())
                    .optimization(opt);
                if cfg!(target_env = "msvc") {
                    cmd
                } else {
                    cmd.arg("-pthread")
                }
            };
            let ir = build(&format!("{name}.ll")).arg("-S").arg("-emit-llvm").compile();
            ir.assert_success();
            let text = std::fs::read_to_string(ir.binary_path).unwrap();
            // MSVC also encodes the marker in symbol names. Check the data initializer.
            assert!(
                !text.contains(r#"c"AMICE_LAZY_DECRYPT_RACE_TEST"#),
                "unprocessed literal in {name}"
            );
            if !inline {
                // Both paths must share one flag, even when the returned pointer
                // forces a whole-string fallback from stack allocation.
                let sites: Vec<_> = text
                    .lines()
                    .filter(|line| {
                        line.contains("call ")
                            && line.contains("i32 104")
                            && (line.contains("@__amice__decrypt_strings_") || line.contains("@simd_xor_cipher_"))
                    })
                    .collect();
                assert_eq!(sites.len(), 2, "{name}: {sites:?}");
                let flags: Vec<_> = sites
                    .iter()
                    .map(|line| {
                        line.split("dec_flag_")
                            .nth(1)
                            .expect("missing write-back flag")
                            .split([',', ')'])
                            .next()
                            .unwrap()
                    })
                    .collect();
                assert_eq!(flags[0], flags[1], "{name}: {sites:?}");
                let decryptor = text
                    .split("\ndefine ")
                    .find(|body| {
                        let header = body.lines().next().unwrap_or_default();
                        header.contains("@__amice__decrypt_strings_") || header.contains("@simd_xor_cipher_")
                    })
                    .unwrap()
                    .split("\n}")
                    .next()
                    .unwrap();
                assert!(
                    decryptor
                        .lines()
                        .any(|l| l.contains("load atomic i32") && l.contains("acquire, align 4"))
                );
                assert!(decryptor.contains("i32 0, i32 1 acq_rel acquire"));
                assert!(
                    decryptor
                        .lines()
                        .any(|l| l.contains("store atomic i32 2") && l.contains("release, align 4"))
                );
            }
            let result = build(&name).compile();
            result.assert_success();
            result.run().assert_success();
        }
    }
}

#[test]
fn lazy_flags_follow_storage_across_modules_and_threads() {
    use common::{detect_llvm_config, llvm_tool_path, output_dir, output_with_watchdog_ref, plugin_path};
    use std::process::Command;

    ensure_plugin_built();
    let dir = output_dir().join("lazy-linked");
    std::fs::create_dir_all(&dir).unwrap();
    let opt = detect_llvm_config().map_or_else(|| "opt".into(), |c| llvm_tool_path(&c.prefix, "opt"));
    let driver = fixture_path("string_encryption", "lazy_linked_threads.cpp", Language::Cpp);
    for algorithm in ["xor", "simd_xor"] {
        let mut build = CppCompileBuilder::new(&driver, &format!("lazy_linked_{algorithm}"))
            .without_plugin()
            .optimization("O2");
        if !cfg!(target_env = "msvc") {
            build = build.arg("-pthread");
        }
        for unit in ["A", "B"] {
            let input = dir.join(format!("{unit}.ll"));
            let transformed = dir.join(format!("{algorithm}-{unit}.ll"));
            std::fs::write(
                &input,
                format!(
                    r#"
@.str.tls = internal thread_local global [4 x i8] c"TLS\00", align 1
@.str.odr = linkonce_odr unnamed_addr constant [4 x i8] c"ABC\00", align 1
@.str.weak = weak_odr constant [4 x i8] c"ODR\00", align 1
define ptr @read_{unit}() nosync memory(none) {{ ret ptr @.str.odr }}
define ptr @weak_{unit}() {{ ret ptr @.str.weak }}
define ptr @tls_{unit}() {{ ret ptr @.str.tls }}
define ptr @caller_{unit}() nosync memory(none) {{
  %p = call ptr @read_{unit}() nosync memory(none)
  ret ptr %p
}}
"#
                ),
            )
            .unwrap();
            let mut cmd = Command::new(&opt);
            ObfuscationConfig {
                string_encryption: Some(true),
                string_algorithm: Some(algorithm.into()),
                string_decrypt_timing: Some("lazy".into()),
                string_stack_alloc: Some(false),
                string_inline_decrypt_fn: Some(false),
                ..ObfuscationConfig::disabled()
            }
            .apply_to_command(&mut cmd);
            cmd.env_remove("AMICE_CONFIG_PATH")
                .env("AMICE_PASS_ORDER", "StringEncryption")
                .arg(format!("--load-pass-plugin={}", plugin_path().display()))
                .args(["-passes=default<O0>", "-verify-each", "-S"])
                .arg(&input)
                .arg("-o")
                .arg(&transformed);
            let output = output_with_watchdog_ref(&mut cmd);
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let ir = std::fs::read_to_string(&transformed).unwrap();
            assert!(ir.contains("@dec_flag_.str.tls = internal thread_local global i32 0"));
            assert!(ir.contains("@.str.odr = internal unnamed_addr global"));
            assert!(ir.contains("@.str.weak = weak_odr constant"));
            assert!(!ir.contains("dec_flag_.str.weak"));
            assert!(!ir.contains("nosync") && !ir.contains("memory(none)"));
            build = build.arg(transformed.to_str().unwrap());
        }
        build.compile().run().assert_success();
    }
}

#[test]
fn lazy_stack_copies_stay_in_their_frame() {
    ensure_plugin_built();
    let source = fixture_path("string_encryption", "lazy_lifetime.c", Language::C);
    for algorithm in ["xor", "simd_xor"] {
        let result = CppCompileBuilder::new(&source, &format!("lazy_lifetime_{algorithm}.ll"))
            .config(ObfuscationConfig {
                string_algorithm: Some(algorithm.into()),
                string_only_llvm_string: Some(false),
                string_inline_decrypt_fn: Some(false),
                ..string_config_lazy_xor_stack()
            })
            .arg("-S")
            .arg("-emit-llvm")
            .optimization("O0")
            .compile();
        result.assert_success();
        let ir = std::fs::read_to_string(result.binary_path).unwrap();
        let body = |name: &str| {
            ir.split_once(&format!("@{name}("))
                .unwrap()
                .1
                .split_once("\n}")
                .unwrap()
                .0
        };
        for name in ["publish", "forward", "offset"] {
            let text = body(name);
            assert!(
                text.contains("dec_flag_") && !text.contains("string_container"),
                "{name}: {text}"
            );
        }
        let local = body("local_only");
        // Clang 23 can retain the numeric address even for noescape. A stack
        // copy is only valid when no component of the pointer is captured.
        if local.contains("captures(address)") {
            assert!(
                local.contains("dec_flag_") && !local.contains("string_container"),
                "{local}"
            );
        } else {
            assert!(
                local.contains("string_container") && !local.contains("dec_flag_"),
                "{local}"
            );
        }
    }
}

#[cfg(feature = "llvm23-1")]
#[test]
fn explicit_no_capture_allows_stack_copies() {
    use common::{detect_llvm_config, llvm_tool_path, output_dir, output_with_watchdog_ref, plugin_path};
    use std::process::Command;

    ensure_plugin_built();
    let dir = output_dir().join("lazy-captures");
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("no-capture.ll");
    std::fs::write(
        &input,
        r#"
@.str = private unnamed_addr constant [11 x i8] c"local data\00", align 1
declare i32 @inspect(ptr captures(none))
define i32 @local_only() {
  %v = call i32 @inspect(ptr captures(none) @.str)
  ret i32 %v
}
"#,
    )
    .unwrap();
    let opt = detect_llvm_config().map_or_else(|| "opt".into(), |c| llvm_tool_path(&c.prefix, "opt"));
    for algorithm in ["xor", "simd_xor"] {
        let mut cmd = Command::new(&opt);
        ObfuscationConfig {
            string_algorithm: Some(algorithm.into()),
            string_only_llvm_string: Some(false),
            string_inline_decrypt_fn: Some(false),
            ..string_config_lazy_xor_stack()
        }
        .apply_to_command(&mut cmd);
        cmd.env_remove("AMICE_CONFIG_PATH")
            .env("AMICE_PASS_ORDER", "StringEncryption")
            .arg(format!("--load-pass-plugin={}", plugin_path().display()))
            .args(["-passes=default<O0>", "-verify-each", "-S", "-o", "-"])
            .arg(&input);
        let output = output_with_watchdog_ref(&mut cmd);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let ir = String::from_utf8(output.stdout).unwrap();
        let body = ir.split_once("@local_only(").unwrap().1.split_once("\n}").unwrap().0;
        assert!(
            body.contains("string_container") && !body.contains("dec_flag_"),
            "{body}"
        );
    }
}
