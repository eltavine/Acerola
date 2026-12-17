# Developing Amice

English | [简体中文](Development_zh_CN.md)

This guide is for contributors modifying, building or testing Amice itself. To use a release, start with [Quick Start](QuickStart_en_US.md).

## Source Builds

Amice is a Cargo workspace built with Rust, `llvm-plugin` and `inkwell`. The main plugin crate is `crates/amice`; release builds produce `target/release/libamice.so` on Linux, `target/release/libamice.dylib` on macOS or `target/release/amice.dll` on Windows.

See [Building from Source](LLVMSetup_en_US.md) for dependencies, LLVM feature mapping and platform commands. The default LLVM feature is `llvm21-1`.

## Rust Test Harness Boundaries

When rustc and the plugin use different LLVM majors, the test harness can use a dedicated “emit IR → opt → llc → link” flow with specific IR compatibility handling. This does not establish support for arbitrary Rust applications. `AMICE_RUST_TOOLCHAIN` selects the test toolchain without changing the plugin's LLVM feature.

## Testing

Integration tests invoke clang with the release plugin, so use `--release`. The test script auto-detects `llvm-config` and also honors `LLVM_SYS_*_PREFIX`.

```bash
# Linux/macOS: build and run all tests
./crates/amice/tests/scripts/run_tests.sh --build

# Run tests matching a name
./crates/amice/tests/scripts/run_tests.sh -v string

# Use cargo directly
cargo test --release --no-default-features --features llvm21-1
cargo test --release --no-default-features --features llvm21-1 --test string_encryption
cargo test --release --no-default-features --features llvm21-1 test_md5

# LLVM 22 example
LLVM_SYS_221_PREFIX=/usr/lib64/llvm22 cargo test --release --no-default-features --features llvm22-1
```

On Windows, complete the [native opt verification](LLVMSetup_en_US.md#windows) first. See [crates/amice/tests/README.md](../crates/amice/tests/README.md) for the scope of the full test scripts.

## Pass transactions and semantic validation

Each registered Amice pass invocation is a separate module transaction. Global settings and function annotations determine whether a transaction is needed. The entry point verifies the input and clones the materialized module in the same LLVMContext. Only the clone is passed to `do_pass`: even a function-level pass can modify callers and globals. Returning `All` discards the clone. Returning `None` triggers candidate IR verification, checks on target information, existing external symbols and selected ABI attributes, and detection of new direct calling convention mismatches. Only then are cached analyses cleared and the contents of the host Module replaced without changing its address. Never retain function, instruction, metadata or analysis handles across a commit.

A transformation error or a failed check discards the entire candidate, leaving previous successful passes intact. By default the error is logged and compilation continues. `AMICE_VALIDATION_POLICY=error` reports an LLVM error after rollback. Rust panic unwinding drops the candidate; `AMICE_PANIC_POLICY` controls panic handling independently. Rollback covers IR, not files, logs, random state, shared context caches or process crashes.

Set `RUST_LOG=amice::validation=debug` for per-pass integer coverage. The validator compares functions with matching names and types without running target code. It models 1–64 bit integers, selected arithmetic and bitwise operations, constant shifts, comparisons, casts, `select`, `freeze`, branches, `switch` and PHIs. Limits are 8 arguments, 32 blocks, 256 argument and instruction slots, and 32 incoming values or cases per PHI or switch.

| Counter | Meaning |
| --- | --- |
| `identical` | The extracted integer programs match; enumeration is unnecessary. This is not IR identity. |
| `exhaustive` | All concrete inputs were compared within the budget, at most 16 input bits in total. |
| `sampled` | Larger domains or insufficient enumeration budgets use 64 deterministic probes, not a proof. |
| `unsupported` | Examples include floating point, memory, pointers, calls, traversed loops, unmodeled poison/undef or unmatched functions. |
| `budget` | Too little of the per-pass budget of four million estimated interpreter steps remains for probing. |

When the source returns normally but the candidate returns a different value or reaches `unreachable`, diagnostics include the function, input and expected result. Unsupported or over-budget functions do not trigger rollback. Even strict mode does not establish general equivalence. Test more complex semantics separately by differential execution.

Rebuild the release plugin before running fault injection and pipeline tests. The latter use `opt -verify-each` to check rollback after partial changes and continued execution of subsequent passes. Clang at `-O0` and `-O2` compares integer results and atomic memory updates before and after transformation.

```bash
cargo build --release --locked -p amice
cargo test --release --locked -p amice --lib validation::
cargo test --release --locked -p amice --test pass_validation
```

---

## Project Layout

| Path | Description |
|:---|:---|
| `crates/amice` | Main clang pass plugin and obfuscation pass implementations |
| `crates/amice-llvm` | LLVM/inkwell extension layer and C++ FFI glue |
| `crates/amice-macro` | `#[amice(...)]` pass registration and config macros |
| `crates/amice-plugin` | Pass manager / pass builder adapter layer |
| `crates/amice-plugin-macros` | Macros for the plugin adapter layer |
| `crates/amice-build-support` | Build-time LLVM detection helpers |
| `docs` | Build, environment variable, function annotation, Android NDK, and troubleshooting docs |
| `scripts` | Android NDK bundle packaging and helper build scripts |

---
