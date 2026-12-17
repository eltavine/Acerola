use super::*;
use amice_plugin::inkwell::{context::Context, memory_buffer::MemoryBuffer};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn parse<'ctx>(ctx: &'ctx Context, ir: &str) -> Module<'ctx> {
    let m = ctx
        .create_module_from_ir(MemoryBuffer::create_from_memory_range_copy(ir.as_bytes(), "fixture"))
        .unwrap();
    m.verify().unwrap();
    m
}

const SAMPLE: &str = r#"
$group = comdat any
@data = linkonce_odr global i8 4, comdat($group)
@alias = alias i8, ptr @data
define i8 @identity(i8 %x) { ret i8 %x }
define i8 @caller(i8 %x) { %v = call i8 @identity(i8 %x) ret i8 %v }
!llvm.module.flags = !{!0}
!0 = !{i32 1, !"test-flag", i32 3}
!labels = !{!1}
!1 = !{ptr @identity, ptr @data}
"#;

#[test]
fn failures_preserve_original_and_allow_next_pass() {
    let ctx = Context::create();
    let mut original = parse(&ctx, SAMPLE);
    let initial = original.print_to_string().to_string();
    let address = original.as_mut_ptr();
    for fault in ["error", "panic", "invalid", "abi", "semantic", "unchanged"] {
        let result = catch_unwind(AssertUnwindSafe(|| {
            stage("fixture", &original, |copy| {
                copy.get_global("data")
                    .unwrap()
                    .set_initializer(&ctx.i8_type().const_zero());
                copy.add_global(ctx.i32_type(), None, "scratch");
                let f = copy.get_function("identity").unwrap();
                let ret = f.get_first_basic_block().unwrap().get_terminator().unwrap();
                match fault {
                    "error" => anyhow::bail!("injected error"),
                    "panic" => panic!("injected panic"),
                    "unchanged" => return Ok(PreservedAnalyses::All),
                    "invalid" => ret.erase_from_basic_block(),
                    "abi" => f.set_call_conventions(8),
                    "semantic" => assert!(ret.set_operand(0, ctx.i8_type().const_zero())),
                    _ => unreachable!(),
                }
                Ok(PreservedAnalyses::None)
            })
        }));
        match fault {
            "panic" => assert!(result.is_err()),
            "unchanged" => assert!(result.unwrap().unwrap().is_none()),
            _ => {
                let error = result.unwrap().err().expect("must reject a faulty pass");
                let expected = match fault {
                    "error" => "injected error",
                    "invalid" => "invalid output IR",
                    "abi" => "ABI changed",
                    "semantic" => "counterexample in identity for [1]",
                    _ => unreachable!(),
                };
                assert!(format!("{error:#}").contains(expected), "{error:#}");
            },
        }
        assert_eq!(original.print_to_string().to_string(), initial);
        original.verify().unwrap();
    }
    for n in 5..10 {
        let candidate = stage("fixture", &original, |m| {
            m.get_global("data")
                .unwrap()
                .set_initializer(&ctx.i8_type().const_int(n, false));
            Ok(PreservedAnalyses::None)
        })
        .unwrap()
        .unwrap();
        // SAFETY: stage verified both modules. No cached analyses or old IR handles exist here.
        unsafe {
            original.commit_candidate(candidate);
        }
        original.verify().unwrap();
        assert_eq!(original.as_mut_ptr(), address);
        let text = original.print_to_string().to_string();
        for marker in [
            "@alias = alias",
            "comdat($group)",
            "!labels",
            "!llvm.module.flags",
            "test-flag",
            "ptr @identity, ptr @data",
        ] {
            assert!(text.contains(marker), "{marker}: {text}");
        }
        assert!(text.contains(&format!("global i8 {n},")), "{text}");
        assert_eq!(original.get_global_metadata_size("labels"), 1);
    }
}

#[test]
fn exhaustive_cfg_and_wide_boundary_counterexamples() {
    let ctx = Context::create();
    let original = parse(&ctx, "define i8 @f(i8 %x) { ret i8 %x }");
    let branch = r#"define i8 @f(i8 %x) {
entry:
  switch i8 %x, label %other [i8 -1, label %special]
special:
  br label %merge
other:
  %wide = sext i8 %x to i64
  %v = trunc i64 %wide to i8
  br label %merge
merge:
  %result = phi i8 [ -1, %special ], [ %v, %other ]
  ret i8 %result
}"#;
    let good = parse(&ctx, branch);
    assert_eq!(integer::compare(&original, &good).unwrap().exhaustive, 1);
    let bad = parse(&ctx, &branch.replace("[ -1,", "[ 0,"));
    let err = integer::compare(&original, &bad).unwrap_err();
    assert!(err.to_string().contains("[255]: expected 255, got 0"), "{err}");
    let original = parse(&ctx, "define i64 @f(i64 %x) { ret i64 %x }");
    let same = parse(&ctx, "define i64 @f(i64 %x) { %v = add i64 %x, 0 ret i64 %v }");
    assert_eq!(integer::compare(&original, &same).unwrap().sampled, 1);
    let bad = parse(
        &ctx,
        "define i64 @f(i64 %x) { %c = icmp slt i64 %x, 0 %r = select i1 %c, i64 0, i64 %x ret i64 %r }",
    );
    assert!(integer::compare(&original, &bad).is_err());
}

#[test]
fn unsupported_is_not_a_proof() {
    let ctx = Context::create();
    let original = parse(&ctx, "define i8 @f(i8 %x) { ret i8 %x }");
    for body in [
        "ret i8 poison",
        "ret i8 undef",
        "%v = add nsw i8 %x, 1 ret i8 %v",
        "%v = shl i8 %x, %x ret i8 %v",
        "br label %loop\nloop: br label %loop",
    ] {
        let candidate = parse(&ctx, &format!("define i8 @f(i8 %x) {{ {body} }}"));
        let stats = integer::compare(&original, &candidate).unwrap();
        assert_eq!(
            (stats.unsupported, stats.exhaustive, stats.sampled),
            (1, 0, 0),
            "{body}"
        );
    }
}

#[test]
fn undefined_or_unknown_paths_do_not_mask_later_failures() {
    let ctx = Context::create();
    let source = parse(&ctx, "define i1 @f(i1 %x) { ret i1 %x }");
    let branch = "define i1 @f(i1 %x) { br i1 %x, label %yes, label %no\nyes: unreachable\nno: ret i1 0 }";
    let candidate = parse(&ctx, branch);
    let error = integer::compare(&source, &candidate).unwrap_err();
    assert!(error.to_string().contains("[1]: expected 1, reached unreachable"));
    assert_eq!(integer::compare(&candidate, &source).unwrap().unsupported, 1);
    for exit in ["unreachable", "br label %no"] {
        let ir = branch
            .replace("yes: unreachable", "yes: ret i1 0")
            .replace("no: ret i1 0", &format!("no: {exit}"));
        let error = integer::compare(&source, &parse(&ctx, &ir)).unwrap_err();
        assert!(error.to_string().contains("counterexample"));
    }
}

#[test]
fn oversized_exhaustive_check_falls_back_to_probes() {
    let ctx = Context::create();
    let original = parse(&ctx, "define i16 @f(i16 %x) { ret i16 %x }");
    let ops = (0..64).map(|i| format!("%v{i} = xor i16 %x, 0\n")).collect::<String>();
    let candidate = parse(&ctx, &format!("define i16 @f(i16 %x) {{ {ops} ret i16 %v63 }}"));
    let stats = integer::compare(&original, &candidate).unwrap();
    assert_eq!((stats.sampled, stats.exhaustive), (1, 0));
    let stats = integer::compare_with_budget(&original, &candidate, 0).unwrap();
    assert_eq!((stats.budget, stats.sampled, stats.exhaustive), (1, 0, 0));
}

#[test]
fn validates_external_storage_and_local_calls() {
    let ctx = Context::create();
    let ir = r#"
@data = constant i32 1, align 8
@llvm.used = appending global [1 x ptr] [ptr @data], section "llvm.metadata"
define internal i32 @local() { ret i32 1 }
define i32 @caller() { %v = call i32 @local() ret i32 %v }
declare void @target(ptr byval(i32) align 8)
"#;
    let original = parse(&ctx, ir);
    for broken in [
        ir.replace("constant i32", "global i32"),
        ir.replace("align 8)", "align 4)"),
        ir.replace("internal i32", "internal fastcc i32"),
        ir.lines()
            .filter(|line| !line.starts_with("@llvm.used"))
            .collect::<Vec<_>>()
            .join("\n"),
    ] {
        assert!(original.check_candidate(&parse(&ctx, &broken)).is_err(), "{broken}");
    }
    let adapted = ir
        .replace("internal i32", "internal fastcc i32")
        .replace("call i32", "call fastcc i32");
    original.check_candidate(&parse(&ctx, &adapted)).unwrap();
}

#[test]
fn repeated_replacement_keeps_blockaddresses_and_module_roots() {
    let ctx = Context::create();
    let mut m = parse(
        &ctx,
        r#"
@addr = global ptr blockaddress(@foo, %done)
@table = constant [2 x ptr] [ptr blockaddress(@foo, %next), ptr blockaddress(@foo, %done)]
@llvm.used = appending global [1 x ptr] [ptr @foo], section "llvm.metadata"
@llvm.compiler.used = appending global [1 x ptr] [ptr @addr], section "llvm.metadata"
@llvm.global_ctors = appending global [1 x { i32, ptr, ptr }] [{ i32, ptr, ptr } { i32 101, ptr @foo, ptr null }]
@dispatch = ifunc void (), ptr @resolver
define internal ptr @resolver() { ret ptr @foo }
define void @foo() { br label %next
next: br label %done
done: ret void }
"#,
    );
    for _ in 0..3 {
        let copy = stage("roots", &m, |_| Ok(PreservedAnalyses::None)).unwrap().unwrap();
        // SAFETY: no analysis manager or old values are retained in this fixture.
        unsafe { m.commit_candidate(copy) };
        m.verify().unwrap();
        let text = m.print_to_string().to_string();
        for marker in [
            "blockaddress(@foo, %done)",
            "[ptr blockaddress(@foo, %next), ptr blockaddress(@foo, %done)]",
            "@llvm.used",
            "@llvm.compiler.used",
            "@llvm.global_ctors",
            "ifunc void (), ptr @resolver",
        ] {
            assert!(text.contains(marker), "{marker}: {text}");
        }
    }
}

#[test]
fn existing_abi_mismatch_does_not_excuse_new_calls() {
    let ctx = Context::create();
    let ir = "declare fastcc void @target()\ndefine void @caller() { call void @target() ret void }";
    let original = parse(&ctx, ir);
    original.check_candidate(&parse(&ctx, ir)).unwrap();
    let extra = parse(&ctx, &ir.replace("ret void", "call void @target() ret void"));
    assert!(
        original
            .check_candidate(&extra)
            .unwrap_err()
            .contains("caller -> target")
    );
}

#[cfg(any(
    feature = "llvm19-1",
    feature = "llvm20-1",
    feature = "llvm21-1",
    feature = "llvm22-1",
    feature = "llvm23-1"
))]
#[test]
fn range_constraints_do_not_produce_spurious_counterexamples() {
    let ctx = Context::create();
    let original = parse(&ctx, "define i8 @f(i8 range(i8 0, 2) %x) { ret i8 %x }");
    let candidate = parse(
        &ctx,
        "define i8 @f(i8 range(i8 0, 2) %x) { %v = and i8 %x, 1 ret i8 %v }",
    );
    assert_eq!(integer::compare(&original, &candidate).unwrap().unsupported, 1);
}

#[test]
fn module_assembly_must_survive_the_transaction() {
    let ctx = Context::create();
    let original = parse(&ctx, r#"module asm ".byte 1""#);
    let same = stage("asm", &original, |_| Ok(PreservedAnalyses::None))
        .unwrap()
        .unwrap();
    original.check_candidate(&same).unwrap();
    let changed = parse(&ctx, r#"module asm ".byte 2""#);
    assert!(
        original
            .check_candidate(&changed)
            .unwrap_err()
            .contains("inline assembly")
    );
}
