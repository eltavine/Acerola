//! Bounded translation validation for pure scalar integer SSA. No target code runs in the compiler.
use amice_llvm::inkwell2::{InstructionExt, is_branch_opcode};
use amice_plugin::inkwell::{
    IntPredicate,
    attributes::{Attribute, AttributeLoc},
    llvm_sys::{
        LLVMTypeKind,
        core::{LLVMGetIntTypeWidth, LLVMGetOperand, LLVMGetParam, LLVMGetTypeKind, LLVMTypeOf},
        prelude::LLVMValueRef,
    },
    module::Module,
    values::{AsValueRef, FunctionValue, InstructionOpcode as Op, InstructionValue, IntValue},
};
use anyhow::{Result, ensure};
use std::collections::HashMap;

// Budget in interpreted instructions, per pass. Larger domains use fixed probes.
const MAX_WORK: usize = 4_000_000;
const MAX_STEPS: usize = 256;
const MAX_INPUT_BITS: u32 = 16;
const PROBES: usize = 64;

#[derive(Debug, Default)]
pub(super) struct Coverage {
    pub identical: usize,
    pub exhaustive: usize,
    pub sampled: usize,
    pub unsupported: usize,
    pub budget: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Operand {
    Slot(usize),
    Constant(u64),
}

#[derive(PartialEq)]
enum Expr {
    Binary(Op, Operand, Operand),
    Compare(IntPredicate, Operand, Operand, u32),
    Select(Operand, Operand, Operand),
    Cast(Op, Operand, u32),
    Phi(Vec<(usize, Operand)>),
}

#[derive(PartialEq)]
enum Exit {
    Unreachable,
    Return(Operand),
    Jump(usize),
    Branch(Operand, usize, usize),
    Switch(Operand, Vec<(u64, usize)>, usize),
}

#[derive(PartialEq)]
struct Block {
    start: usize,
    expressions: Vec<(Expr, u32)>,
    exit: Exit,
}

#[derive(PartialEq)]
struct Program {
    widths: Vec<u32>,
    blocks: Vec<Block>,
    cost: usize,
}

fn mask(bits: u32) -> u64 {
    u64::MAX >> (64 - bits)
}
fn signed(value: u64, bits: u32) -> i64 {
    ((value << (64 - bits)) as i64) >> (64 - bits)
}

fn width(value: LLVMValueRef) -> Option<u32> {
    // SAFETY: the caller holds a live value from verified IR. Check the raw
    // kind before asking Inkwell to classify target extension or token types.
    unsafe {
        let ty = LLVMTypeOf(value);
        if LLVMGetTypeKind(ty) != LLVMTypeKind::LLVMIntegerTypeKind {
            return None;
        }
        let bits = LLVMGetIntTypeWidth(ty);
        (bits <= 64).then_some(bits)
    }
}

enum Outcome {
    Returned(u64),
    Unreachable,
}

impl Program {
    fn read<'ctx>(function: FunctionValue<'ctx>) -> Option<Self> {
        if function.get_type().is_var_arg()
            || function.count_params() > 8
            || !(1..=32).contains(&function.count_basic_blocks())
        {
            return None;
        }
        // Outside a range attribute, an integer is poison. Do not compare
        // values from that domain as if they were unconstrained bit patterns.
        let range = Attribute::get_named_enum_kind_id("range");
        if range != 0
            && (function.get_enum_attribute(AttributeLoc::Return, range).is_some()
                || (0..function.count_params())
                    .any(|i| function.get_enum_attribute(AttributeLoc::Param(i), range).is_some()))
        {
            return None;
        }
        let mut slots = HashMap::new();
        let mut widths = Vec::new();
        for i in 0..function.count_params() {
            // SAFETY: the index is bounded by the parameter count.
            let ptr = unsafe { LLVMGetParam(function.as_value_ref(), i) };
            widths.push(width(ptr)?);
            slots.insert(ptr, i as usize);
        }
        let mut cost = widths.len();
        let mut ids = HashMap::new();
        for (id, bb) in function.get_basic_block_iter().enumerate() {
            ids.insert(bb, id);
            for inst in bb.get_instructions() {
                if cost == MAX_STEPS {
                    return None;
                }
                slots.insert(inst.as_value_ref(), cost);
                cost += 1;
            }
        }
        let read = |v: IntValue<'_>| {
            width(v.as_value_ref())?;
            if let Some(i) = slots.get(&v.as_value_ref()) {
                Some(Operand::Slot(*i))
            } else {
                v.get_zero_extended_constant().map(Operand::Constant)
            }
        };
        let input = |inst: InstructionValue<'ctx>, n| {
            if n >= inst.get_num_operands() {
                return None;
            }
            // SAFETY: only construct a typed value after checking the operand's raw kind.
            let ptr = unsafe { LLVMGetOperand(inst.as_value_ref(), n) };
            width(ptr)?;
            Some(unsafe { IntValue::new(ptr) })
        };
        let mut blocks = Vec::new();
        for bb in function.get_basic_block_iter() {
            let start = slots[&bb.get_first_instruction()?.as_value_ref()];
            let mut expressions = Vec::new();
            let mut exit = None;
            for inst in bb.get_instructions() {
                let op = inst.get_opcode();
                let arg = |n| read(input(inst, n)?);
                if inst.is_terminator() {
                    exit = Some(match op {
                        Op::Unreachable => Exit::Unreachable,
                        Op::Return => Exit::Return(arg(0)?),
                        Op::Switch => {
                            let switch = inst.into_switch_inst();
                            if switch.get_case_num() > 32 {
                                return None;
                            }
                            let mut cases = Vec::new();
                            let condition = arg(0)?;
                            for (case, dest) in switch.get_cases() {
                                cases.push((case.into_int_value().get_zero_extended_constant()?, ids[&dest]));
                            }
                            cost += cases.len();
                            Exit::Switch(condition, cases, ids[&switch.get_default_block()])
                        },
                        _ if is_branch_opcode(op) => {
                            let branch = inst.into_branch_inst();
                            let first = ids[&branch.get_successor(0)?];
                            if inst.get_num_operands() == 1 {
                                Exit::Jump(first)
                            } else {
                                Exit::Branch(arg(0)?, first, ids[&branch.get_successor(1)?])
                            }
                        },
                        _ => return None,
                    });
                    continue;
                }
                let bits = width(inst.as_value_ref())?;
                if inst.has_poison_generating_flags() {
                    return None;
                }
                let expr = match op {
                    Op::Add | Op::Sub | Op::Mul | Op::And | Op::Or | Op::Xor => Expr::Binary(op, arg(0)?, arg(1)?),
                    Op::Shl | Op::LShr | Op::AShr => {
                        let shift = arg(1)?;
                        if !matches!(shift, Operand::Constant(k) if k < u64::from(bits)) {
                            return None;
                        }
                        Expr::Binary(op, arg(0)?, shift)
                    },
                    Op::ICmp => Expr::Compare(
                        inst.get_icmp_predicate()?,
                        arg(0)?,
                        arg(1)?,
                        width(input(inst, 0)?.as_value_ref())?,
                    ),
                    Op::Select => Expr::Select(arg(0)?, arg(1)?, arg(2)?),
                    Op::ZExt | Op::SExt | Op::Trunc | Op::Freeze => {
                        Expr::Cast(op, arg(0)?, width(input(inst, 0)?.as_value_ref())?)
                    },
                    Op::Phi => {
                        let phi = inst.into_phi_inst().into_phi_value();
                        if phi.count_incoming() > 32 {
                            return None;
                        }
                        let mut incoming = Vec::new();
                        for (v, pred) in phi.get_incomings() {
                            incoming.push((ids[&pred], read(v.into_int_value())?));
                        }
                        cost += incoming.len();
                        Expr::Phi(incoming)
                    },
                    _ => return None,
                };
                expressions.push((expr, bits));
            }
            blocks.push(Block {
                start,
                expressions,
                exit: exit?,
            });
        }
        Some(Self { widths, blocks, cost })
    }

    fn eval(&self, args: &[u64]) -> Option<Outcome> {
        let mut slots = [0; MAX_STEPS];
        slots[..args.len()].copy_from_slice(args);
        let (mut pred, mut current, mut seen) = (usize::MAX, 0, 0u32);
        loop {
            if seen & (1 << current) != 0 {
                return None;
            }
            seen |= 1 << current;
            let block = &self.blocks[current];
            for (i, (expr, bits)) in block.expressions.iter().enumerate() {
                let get = |v| match v {
                    Operand::Slot(n) => slots[n],
                    Operand::Constant(c) => c,
                };
                let value = match *expr {
                    Expr::Binary(op, a, b) => {
                        let (x, y) = (get(a), get(b));
                        match op {
                            Op::Add => x.wrapping_add(y),
                            Op::Sub => x.wrapping_sub(y),
                            Op::Mul => x.wrapping_mul(y),
                            Op::And => x & y,
                            Op::Or => x | y,
                            Op::Xor => x ^ y,
                            Op::Shl => x << y,
                            Op::LShr => x >> y,
                            Op::AShr => (signed(x, *bits) >> y) as u64,
                            _ => return None,
                        }
                    },
                    Expr::Compare(p, a, b, w) => {
                        use IntPredicate::*;
                        let (x, y) = (get(a), get(b));
                        u64::from(match p {
                            EQ => x == y,
                            NE => x != y,
                            ULT => x < y,
                            ULE => x <= y,
                            UGT => x > y,
                            UGE => x >= y,
                            SLT => signed(x, w) < signed(y, w),
                            SLE => signed(x, w) <= signed(y, w),
                            SGT => signed(x, w) > signed(y, w),
                            SGE => signed(x, w) >= signed(y, w),
                        })
                    },
                    Expr::Select(c, yes, no) => get(if get(c) == 0 { no } else { yes }),
                    Expr::Cast(Op::SExt, a, w) => signed(get(a), w) as u64,
                    Expr::Cast(_, a, _) => get(a),
                    Expr::Phi(ref incoming) => get(incoming.iter().find(|(id, _)| *id == pred)?.1),
                };
                slots[block.start + i] = value & mask(*bits);
            }
            let get = |v| match v {
                Operand::Slot(n) => slots[n],
                Operand::Constant(c) => c,
            };
            pred = current;
            current = match &block.exit {
                Exit::Unreachable => return Some(Outcome::Unreachable),
                Exit::Return(v) => return Some(Outcome::Returned(get(*v))),
                Exit::Jump(id) => *id,
                Exit::Branch(c, yes, no) => {
                    if get(*c) == 0 {
                        *no
                    } else {
                        *yes
                    }
                },
                Exit::Switch(v, cases, default) => {
                    cases.iter().find(|(val, _)| *val == get(*v)).map_or(*default, |p| p.1)
                },
            };
        }
    }
}

fn probe(n: usize, index: usize, bits: u32) -> u64 {
    let high = 1u64 << (bits - 1);
    let value = match n {
        0 => 0,
        1 => 1,
        2 => u64::MAX,
        3 => high,
        4 => high - 1,
        5..=12 => {
            if n - 5 == index {
                1
            } else {
                0
            }
        },
        13..=20 => {
            if n - 13 == index {
                high
            } else {
                0
            }
        },
        _ => {
            let mut x = ((n * 8 + index) as u64).wrapping_mul(0x9e3779b97f4a7c15);
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
            x ^ (x >> 31)
        },
    };
    value & mask(bits)
}

pub(super) fn compare(before: &Module<'_>, after: &Module<'_>) -> Result<Coverage> {
    compare_with_budget(before, after, MAX_WORK)
}

pub(super) fn compare_with_budget(before: &Module<'_>, after: &Module<'_>, mut work: usize) -> Result<Coverage> {
    let mut stats = Coverage::default();
    for old in before.get_functions().filter(|f| f.count_basic_blocks() > 0) {
        let name = old.get_name().to_string_lossy();
        let Some(new) = old
            .get_name()
            .to_str()
            .ok()
            .filter(|s| !s.is_empty())
            .and_then(|s| after.get_function(s))
        else {
            stats.unsupported += 1;
            continue;
        };
        let (Some(a), Some(b)) = (Program::read(old), Program::read(new)) else {
            stats.unsupported += 1;
            continue;
        };
        if old.get_type() != new.get_type() {
            stats.unsupported += 1;
            continue;
        }
        let bits: u32 = a.widths.iter().sum();
        if a == b {
            stats.identical += 1;
            continue;
        }
        let per_input = a.cost + b.cost;
        let exhaustive = bits <= MAX_INPUT_BITS && (per_input << bits) <= work;
        let count = if exhaustive { 1usize << bits } else { PROBES };
        let cost = per_input * count;
        if cost > work {
            stats.budget += 1;
            continue;
        }
        work -= cost;
        let mut incomplete = false;
        let mut args = vec![0; a.widths.len()];
        for n in 0..count {
            let mut packed = n as u64;
            for (index, &width) in a.widths.iter().enumerate() {
                args[index] = if exhaustive {
                    let v = packed & mask(width);
                    packed >>= width;
                    v
                } else {
                    probe(n, index, width)
                };
            }
            // Undefined source paths and unmodeled loops must not hide a
            // counterexample on another input, or count as a complete check.
            let Some(Outcome::Returned(x)) = a.eval(&args) else {
                incomplete = true;
                continue;
            };
            match b.eval(&args) {
                Some(Outcome::Returned(y)) => ensure!(
                    x == y,
                    "integer counterexample in {name} for {args:?}: expected {x}, got {y}"
                ),
                Some(Outcome::Unreachable) => {
                    anyhow::bail!("integer counterexample in {name} for {args:?}: expected {x}, reached unreachable")
                },
                None => incomplete = true,
            }
        }
        if incomplete {
            stats.unsupported += 1;
        } else if exhaustive {
            stats.exhaustive += 1;
        } else {
            stats.sampled += 1;
        }
    }
    Ok(stats)
}
