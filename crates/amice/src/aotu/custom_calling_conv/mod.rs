use crate::config::{Config, CustomCallingConvConfig};
use crate::pass_registry::{AmiceFunctionPass, AmicePass, AmicePassFlag};
use amice_llvm::inkwell2::FunctionExt;
use amice_macro::amice;
use amice_plugin::PreservedAnalyses;
use amice_plugin::inkwell::{
    attributes::{Attribute, AttributeLoc},
    llvm_sys::{
        LLVMCallConv::{LLVMCCallConv, LLVMFastCallConv, LLVMPreserveMostCallConv},
        core::{
            LLVMGetFirstUse, LLVMGetNextUse, LLVMGetNumOperands, LLVMGetOperandUse, LLVMGetUser, LLVMIsACallInst,
            LLVMIsAConstantArray, LLVMIsAConstantExpr, LLVMIsAConstantStruct, LLVMIsAInvokeInst,
        },
    },
    module::{Linkage, Module},
    values::{AsValueRef, CallSiteValue, FunctionValue, GlobalValue, InstructionOpcode},
};
use std::collections::HashSet;

#[amice(
    priority = 1121,
    name = "CustomCallingConv",
    flag = AmicePassFlag::PipelineStart | AmicePassFlag::FunctionLevel,
    config = CustomCallingConvConfig,
)]
#[derive(Default)]
pub struct CustomCallingConv {}

impl AmicePass for CustomCallingConv {
    fn init(&mut self, cfg: &Config, _flag: AmicePassFlag) {
        self.default_config = cfg.custom_calling_conv.clone();
    }

    fn do_pass(&self, module: &mut Module<'_>) -> anyhow::Result<PreservedAnalyses> {
        let Some(annotations) = module.get_global("llvm.global.annotations") else {
            return Ok(PreservedAnalyses::All);
        };
        let triple = module.get_triple();
        let arch = triple
            .as_str()
            .to_bytes()
            .split(|&c| c == b'-')
            .next()
            .unwrap_or_default();
        let preserve_most = matches!(arch, b"x86_64" | b"aarch64" | b"arm64");
        let mut changed = false;
        for function in module.get_functions() {
            if !matches!(function.get_linkage(), Linkage::Internal | Linkage::Private)
                || function.get_call_conventions() != LLVMCCallConv as u32
                || function.get_type().is_var_arg()
                || function.is_llvm_function()
                || function.is_undef_function()
                || function.is_inline_marked()
            {
                continue;
            }
            let cfg = match self.parse_function_annotations(module, function) {
                Ok(cfg) => cfg,
                Err(err) => {
                    warn!("skipping {:?}: {err}", function.get_name());
                    continue;
                },
            };
            if !cfg.enable || has_abi_constraints(function) {
                continue;
            }
            let Some(calls) = direct_calls(function, annotations) else {
                continue;
            };

            // Select once per definition, after validating *all* uses. No runtime
            // reference may be left calling the function with its previous ABI.
            let convention = if cfg.random && preserve_most && rand::random() {
                LLVMPreserveMostCallConv
            } else {
                LLVMFastCallConv
            } as u32;
            function.set_call_conventions(convention);
            for call in calls {
                call.set_call_convention(convention);
            }
            changed = true;
        }
        Ok(if changed {
            PreservedAnalyses::None
        } else {
            PreservedAnalyses::All
        })
    }
}

fn has_abi_constraints(function: FunctionValue<'_>) -> bool {
    let has_attr = |loc, name| {
        let kind = Attribute::get_named_enum_kind_id(name);
        kind != 0 && function.get_enum_attribute(loc, kind).is_some()
    };
    // Target-specific entry points and forwarding thunks carry string attributes.
    ["thunk", "interrupt", "interrupt-handler"]
        .iter()
        .any(|name| function.get_string_attribute(AttributeLoc::Function, name).is_some())
        || ["naked", "returns_twice", "presplitcoroutine"]
            .iter()
            .any(|name| has_attr(AttributeLoc::Function, name))
        || (0..function.count_params()).any(|index| {
            ["inalloca", "preallocated", "swiftself", "swifterror", "swiftasync", "nest"]
                .iter()
                .any(|name| has_attr(AttributeLoc::Param(index), name))
        })
        // A musttail also constrains the *caller*. Older LLVM-C versions expose
        // only a combined test for tail and musttail.
        || function.get_basic_block_iter().any(|block| {
            block.get_instructions().any(|inst| {
                inst.get_opcode() == InstructionOpcode::Call && inst.is_tail_call().unwrap_or(true)
            })
        })
}

/// Permit constants only on paths ending at the compiler's annotation table.
/// A global initializer, alias, casted call, or any other address use vetoes the rewrite.
fn direct_calls<'ctx>(
    function: FunctionValue<'ctx>,
    annotations: GlobalValue<'ctx>,
) -> Option<Vec<CallSiteValue<'ctx>>> {
    let target = function.as_value_ref();
    let mut pending = vec![target];
    let mut visited = HashSet::new();
    let mut calls = Vec::new();
    while let Some(value) = pending.pop() {
        if !visited.insert(value) {
            continue;
        }
        // SAFETY: The function and its users remain live throughout this read-only
        // walk. Only checked CallInst/InvokeInst values become CallSiteValues.
        unsafe {
            let mut usage = LLVMGetFirstUse(value);
            while !usage.is_null() {
                let user = LLVMGetUser(usage);
                let operand = usage;
                usage = LLVMGetNextUse(usage);
                if user == annotations.as_value_ref() {
                    continue;
                }
                if !LLVMIsAConstantStruct(user).is_null()
                    || !LLVMIsAConstantArray(user).is_null()
                    || !LLVMIsAConstantExpr(user).is_null()
                {
                    pending.push(user);
                    continue;
                }
                let is_call = !LLVMIsACallInst(user).is_null();
                if value != target || (!is_call && LLVMIsAInvokeInst(user).is_null()) {
                    return None;
                }
                let call = CallSiteValue::new(user);
                // CallBase stores the callee last. Compare the Use itself since
                // the same function can also be passed as an argument or bundle.
                if LLVMGetOperandUse(user, LLVMGetNumOperands(user) as u32 - 1) != operand
                    || call.get_called_fn_value() != Some(function)
                    || call.get_call_convention() != LLVMCCallConv as u32
                    || (is_call && call.is_tail_call())
                {
                    return None;
                }
                calls.push(call);
            }
        }
    }
    (!calls.is_empty()).then_some(calls)
}
