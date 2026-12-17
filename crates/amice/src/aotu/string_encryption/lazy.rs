use super::{EncryptedGlobalValue, STACK_ALLOC_THRESHOLD};
use amice_llvm::inkwell2::{BasicBlockExt, BuilderExt};
use amice_plugin::inkwell::{
    AtomicOrdering, IntPredicate,
    attributes::{Attribute, AttributeLoc},
    basic_block::BasicBlock,
    builder::Builder,
    module::{Linkage, Module},
    values::{
        AsValueRef, BasicValue, CallSiteValue, FunctionValue, GlobalValue, InstructionOpcode, InstructionValue,
        PointerValue,
    },
};
use anyhow::Context;

/// A stack copy may only replace a use that cannot retain its address. Derived
/// pointers (GEP, casts, PHIs) and stores can escape through later instructions.
fn stack_alignment(inst: InstructionValue<'_>, operand: u32) -> Option<u32> {
    match inst.get_opcode() {
        InstructionOpcode::Load => inst.get_alignment().ok(),
        InstructionOpcode::Call | InstructionOpcode::Invoke => {
            // SAFETY: both opcodes above are CallBase instructions.
            let call = unsafe { CallSiteValue::new(inst.as_value_ref()) };
            if operand >= call.count_arguments()
                || (inst.get_opcode() == InstructionOpcode::Call && call.is_tail_call())
            {
                return None;
            }
            let attr = |name| {
                let id = Attribute::get_named_enum_kind_id(name);
                (id != 0)
                    .then(|| call.get_enum_attribute(AttributeLoc::Param(operand), id))
                    .flatten()
            };
            // LLVM replaced nocapture with captures(none), encoded as zero.
            if attr("nocapture").is_none() && !attr("captures").is_some_and(|a| a.get_enum_value() == 0) {
                return None;
            }
            Some(attr("align").map_or(1, |a| a.get_enum_value() as u32))
        },
        _ => None,
    }
}

/// All sites for a field must use the same source representation. Mixing a stack
/// copy with in-place writes could read partially decrypted bytes or XOR twice.
pub(super) enum Destination<'ctx> {
    Stack(Vec<PointerValue<'ctx>>),
    WriteBack(GlobalValue<'ctx>),
}

impl<'ctx> Destination<'ctx> {
    pub(super) fn prepare(
        module: &Module<'ctx>,
        string: &EncryptedGlobalValue<'ctx>,
        stack: bool,
        allow_non_entry: bool,
    ) -> Self {
        let ctx = module.get_context();
        let i32_ty = ctx.i32_type();
        if stack
            && string.str_len <= STACK_ALLOC_THRESHOLD
            && string.field_index.is_none()
            && string.global.is_constant()
            && let Some(alignments) = string
                .users
                .iter()
                .map(|&(inst, operand)| stack_alignment(inst, operand))
                .collect::<Option<Vec<_>>>()
        {
            let builder = ctx.create_builder();
            let size = i32_ty.const_int(u64::from(string.str_len) + 1, false);
            let mut buffers = Vec::with_capacity(string.users.len());
            for (&(inst, _), alignment) in string.users.iter().zip(alignments) {
                let point = if allow_non_entry {
                    inst
                } else {
                    let Some(entry) = inst
                        .get_parent()
                        .and_then(|b| b.get_parent())
                        .and_then(|f| f.get_first_basic_block())
                    else {
                        break;
                    };
                    entry.get_first_insertion_pt()
                };
                builder.position_before(&point);
                let Ok(buffer) = builder.build_array_alloca(ctx.i8_type(), size, "string_container") else {
                    break;
                };
                let alloca = buffer.as_instruction_value().expect("array alloca is an instruction");
                if alloca
                    .set_alignment(string.global.get_alignment().max(alignment).max(1))
                    .is_err()
                {
                    alloca.erase_from_basic_block();
                    break;
                }
                buffers.push(buffer);
            }
            if buffers.len() == string.users.len() {
                return Self::Stack(buffers);
            }
            // No uses have been rewritten yet, so these allocations have no users.
            for buffer in buffers {
                if let Some(alloca) = buffer.as_instruction_value() {
                    alloca.erase_from_basic_block();
                }
            }
        }
        string.global.set_constant(false);
        let name = string.global.get_name().to_string_lossy();
        let flag = module.add_global(i32_ty, None, &format!("dec_flag_{name}"));
        flag.set_initializer(&i32_ty.const_zero());
        flag.set_linkage(Linkage::Internal);
        flag.set_alignment(4);
        flag.set_thread_local_mode(string.global.get_thread_local_mode());
        Self::WriteBack(flag)
    }
}

/// Connect the decryptor entry to the byte loop and return the loop's completion
/// target. Only the owner of 0 -> 1 may write the bytes and publish state 2.
pub(super) fn guard<'ctx>(
    builder: &Builder<'ctx>,
    function: FunctionValue<'ctx>,
    flag: Option<PointerValue<'ctx>>,
    decrypt: BasicBlock<'ctx>,
    exit: BasicBlock<'ctx>,
) -> anyhow::Result<BasicBlock<'ctx>> {
    let Some(flag) = flag else {
        builder.build_unconditional_branch(decrypt)?;
        return Ok(exit);
    };
    let ctx = decrypt.get_context();
    let ty = ctx.i32_type();
    let ready = ty.const_int(2, false);
    let check = ctx.append_basic_block(function, "check_state");
    let claim = ctx.append_basic_block(function, "claim");
    let finish = ctx.append_basic_block(function, "finish");
    let publish = ctx.append_basic_block(function, "publish");
    // Stack copies and startup constructors pass null and never touch shared state.
    let unguarded = builder.build_is_null(flag, "unguarded")?;
    builder.build_conditional_branch(unguarded, decrypt, check)?;

    builder.position_at_end(check);
    let state = builder.build_load2(ty, flag, "state")?.into_int_value();
    let load = state.as_instruction_value().context("expected a state load")?;
    load.set_alignment(4)?;
    load.set_atomic_ordering(AtomicOrdering::Acquire)?;
    // Readers of state 2 see all the bytes written before the release store.
    // While state is 1, poll with loads only. No RMW on the completed path.
    let done = builder.build_int_compare(IntPredicate::EQ, state, ready, "ready")?;
    let pending = ctx.append_basic_block(function, "pending");
    builder.build_conditional_branch(done, exit, pending)?;
    builder.position_at_end(pending);
    let idle = builder.build_int_compare(IntPredicate::EQ, state, ty.const_zero(), "idle")?;
    builder.build_conditional_branch(idle, claim, check)?;

    builder.position_at_end(claim);
    let result = builder.build_cmpxchg(
        flag,
        ty.const_zero(),
        ty.const_int(1, false),
        AtomicOrdering::AcquireRelease,
        AtomicOrdering::Acquire,
    )?;
    let owner = builder.build_extract_value(result, 1, "owner")?.into_int_value();
    builder.build_conditional_branch(owner, decrypt, check)?;

    builder.position_at_end(finish);
    builder.build_conditional_branch(unguarded, exit, publish)?;
    builder.position_at_end(publish);
    let store = builder.build_store(flag, ready)?;
    store.set_alignment(4)?;
    store.set_atomic_ordering(AtomicOrdering::Release)?;
    builder.build_unconditional_branch(exit)?;
    Ok(finish)
}
