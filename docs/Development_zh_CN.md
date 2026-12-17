# 开发 Amice

[English](Development_en_US.md) | 简体中文

本文面向修改、构建或测试 Amice 本身的贡献者。直接使用发布版请从 [快速上手](QuickStart_zh_CN.md) 开始。

## 源码构建

Amice 是基于 Rust、`llvm-plugin` 和 `inkwell` 的 Cargo workspace。主插件 crate 位于 `crates/amice`；release 构建产物为 Linux 的 `target/release/libamice.so`、macOS 的 `target/release/libamice.dylib` 或 Windows 的 `target/release/amice.dll`。

依赖安装、LLVM feature 对应和各平台命令见 [从源码构建](LLVMSetup_zh_CN.md)。默认 LLVM feature 为 `llvm21-1`。

## Rust 集成测试的边界

测试工具在 rustc 与插件的 LLVM 主版本不同时，可以使用专门的“输出 IR → opt → llc → 链接”流程；其中包含特定 IR 兼容处理，不应把这个测试能力当作任意 Rust 项目的接入保证。`AMICE_RUST_TOOLCHAIN` 选择测试工具链，不改变插件的 LLVM feature。

## 测试

集成测试会调用 clang 加载 release 版插件，因此请使用 `--release`。测试脚本会自动探测 `llvm-config`，也支持 `LLVM_SYS_*_PREFIX`。

```bash
# Linux/macOS：构建并运行全部测试
./crates/amice/tests/scripts/run_tests.sh --build

# 只运行名称匹配的测试
./crates/amice/tests/scripts/run_tests.sh -v string

# 直接使用 cargo
cargo test --release --no-default-features --features llvm21-1
cargo test --release --no-default-features --features llvm21-1 --test string_encryption
cargo test --release --no-default-features --features llvm21-1 test_md5

# LLVM 22 示例
LLVM_SYS_221_PREFIX=/usr/lib64/llvm22 cargo test --release --no-default-features --features llvm22-1
```

Windows 请先完成 [原生 opt 验证](LLVMSetup_zh_CN.md#windows)。完整测试脚本的适用范围见 [crates/amice/tests/README.md](../crates/amice/tests/README.md)。

## Pass 事务与语义验证

每次注册的 Amice Pass 调用都是一个独立的模块级事务。全局开关和函数注解决定是否有必要进入事务。入口先检查输入 IR，在同一 LLVMContext 中克隆已物化的模块，只对副本调用 `do_pass`。即使是函数级 Pass，也可能同时修改调用点和全局状态。返回 `All` 时丢弃副本；返回 `None` 时先检查候选 IR、目标信息、原有外部符号及部分 ABI 属性，并检查是否增加了直接调用约定不匹配。验证通过后才清理原模块的分析缓存，保留宿主 Module 地址并替换其内容。不要跨事务保存函数、指令、元数据或分析结果的句柄。

变换报错或检查失败会丢弃整个候选模块，已成功的前序 Pass 不受影响。默认记录错误并继续；设置 `AMICE_VALIDATION_POLICY=error` 可在回滚后向 LLVM 报错。Rust panic 展开时会释放副本，另由 `AMICE_PANIC_POLICY` 控制。回滚只覆盖 IR，不覆盖文件、日志、随机数状态、共享上下文的内部缓存或进程崩溃。

设置 `RUST_LOG=amice::validation=debug` 查看各 Pass 的整数检查统计。验证器对照原模块和候选模块中的同名同类型函数，不执行目标代码。它支持 1–64 位整数、部分算术和位运算、常量移位、比较、转换、`select`、`freeze`、分支、`switch` 和 PHI。最多 8 个参数、32 个块、256 个参数与指令槽；每个 PHI 或 switch 最多 32 个输入或 case。

| 统计 | 含义 |
| --- | --- |
| `identical` | 提取的整数程序相同，无需枚举；不代表整份 IR 相同。 |
| `exhaustive` | 总输入位数不超过 16，且预算允许，已对照所有具体输入。 |
| `sampled` | 更大的输入域或穷举预算不足时执行 64 次确定性探测，不能证明等价。 |
| `unsupported` | 例如浮点、内存、指针、调用、走到循环、未建模的 poison/undef，或无法配对。 |
| `budget` | 本次 Pass 的 400 万估算解释步骤已不足以进行探测。 |

原函数正常返回而候选结果不同或进入 `unreachable` 时，诊断包含函数、输入和预期结果。未覆盖和预算不足不会触发回滚，严格模式也不是完整等价性证明。复杂语义需要另做运行时差分测试。

先重建 release 插件，再运行故障注入和真实管线测试。后者用 `opt -verify-each` 检查部分改写后的回滚与后续 Pass，并用 Clang 在 `-O0`、`-O2` 下对照原始和变换后的整数结果及原子内存更新。

```bash
cargo build --release --locked -p amice
cargo test --release --locked -p amice --lib validation::
cargo test --release --locked -p amice --test pass_validation
```

---

## 项目结构

| 路径 | 说明 |
|:---|:---|
| `crates/amice` | 主 clang pass 插件，注册和实现各类混淆 pass |
| `crates/amice-llvm` | LLVM/inkwell 扩展层和 C++ FFI glue |
| `crates/amice-macro` | `#[amice(...)]` pass 注册宏和配置宏 |
| `crates/amice-plugin` | pass manager / pass builder 适配层 |
| `crates/amice-plugin-macros` | plugin 适配层宏 |
| `crates/amice-build-support` | 构建期 LLVM 探测辅助 |
| `docs` | 构建、环境变量、函数注解、Android NDK 和排障文档 |
| `scripts` | Android NDK bundle 打包和辅助构建脚本 |

---
