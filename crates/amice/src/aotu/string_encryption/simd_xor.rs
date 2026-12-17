use super::{
    EncryptedGlobalValue, StringEncryptionAlgo, array_as_const_string_bytes, global_has_unsupported_user,
    is_const_string_array, lazy, rebuild_const_string,
};
use crate::config::{StringDecryptTiming as DecryptTiming, StringEncryptionConfig};
use amice_llvm::const_array;
use amice_llvm::inkwell2::{BuilderExt, ModuleExt};
use amice_llvm::ptr_type;
use amice_plugin::inkwell;
use amice_plugin::inkwell::AddressSpace;
use amice_plugin::inkwell::attributes::{Attribute, AttributeLoc};
use amice_plugin::inkwell::module::{Linkage, Module};
use amice_plugin::inkwell::values::{BasicValue, BasicValueEnum, FunctionValue, GlobalValue};
use anyhow::{Context, anyhow};
use log::debug;
use rand::RngExt;

#[derive(Default)]
pub(super) struct SimdXorAlgo {
    pub(super) key: [u8; 32],
}

impl StringEncryptionAlgo for SimdXorAlgo {
    fn initialize(&mut self, _cfg: &StringEncryptionConfig, _module: &mut Module<'_>) -> anyhow::Result<()> {
        rand::rng().fill(&mut self.key);
        Ok(())
    }

    fn do_string_encrypt(&mut self, cfg: &StringEncryptionConfig, module: &mut Module<'_>) -> anyhow::Result<()> {
        do_handle(cfg, module, &self.key)
    }
}

fn do_handle<'a>(cfg: &StringEncryptionConfig, module: &mut Module<'a>, key: &[u8; 32]) -> anyhow::Result<()> {
    let ctx = module.get_context();
    let i8_ty = ctx.i8_type();
    let vector256 = i8_ty.array_type(32);

    let is_lazy_mode = matches!(cfg.timing, DecryptTiming::Lazy);

    let global_key = module.add_global(vector256, Some(AddressSpace::default()), "");
    let array_values = key.map(|c| i8_ty.const_int(c as u64, false));
    global_key.set_initializer(&const_array(i8_ty, &array_values));

    let string_global_values: Vec<EncryptedGlobalValue<'a>> = module
        .get_globals()
        .filter(|global| !matches!(global.get_linkage(), Linkage::External))
        .filter(|global| {
            (!cfg.only_dot_str || global.get_name().to_str().is_ok_and(|s| s.starts_with(".str")))
                && global
                    .get_section()
                    .is_none_or(|section| section.to_str() != Ok("llvm.metadata"))
        })
        .filter_map(|global| {
            let init = global.get_initializer()?;
            let mut string_fields = Vec::new();
            let mut struct_value: Option<_> = None;

            match init {
                // 情况 A: 传统的 C-style 字符串直接就是 ArrayValue
                BasicValueEnum::ArrayValue(arr) => {
                    if is_const_string_array(&arr) && arr.get_type().len() > 1 {
                        string_fields.push((None, arr)); // None 表示不是结构体成员
                    }
                },
                // 情况 B: 结构体（适配 Rust String, C++ NTTP 结构体等）
                BasicValueEnum::StructValue(stru) => {
                    for i in 0..stru.count_fields() {
                        if let Some(field) = stru.get_field_at_index(i) {
                            if let BasicValueEnum::ArrayValue(arr) = field {
                                if is_const_string_array(&arr) && arr.get_type().len() > 1 {
                                    string_fields.push((Some(i), arr)); // 记录字段索引
                                }
                            }
                        }
                    }
                    struct_value = Some(stru);
                },
                _ => return None,
            }

            if string_fields.is_empty() {
                None
            } else if global_has_unsupported_user(&global) {
                // 使用者含 inkwell 不支持的值类别（如 MSVC catchpad 引用 RTTI
                // typeinfo，issue #99）：整体跳过，这类全局并非机密字符串，
                // 且逐使用点插入会在使用收集阶段崩溃
                debug!(
                    "(strenc) skipping {:?}: user has unsupported value type",
                    global.get_name()
                );
                None
            } else {
                // 返回全局变量及其内部所有的待加密字符串信息
                Some((global, struct_value, string_fields))
            }
        })
        .flat_map(|(global, stru, string_fields)| {
            // 这里的 string_fields 是 Vec<(Option<usize>, ArrayValue)>
            string_fields.into_iter().filter_map(move |(field_idx, arr)| {
                if arr.is_undef() || arr.is_null() {
                    debug!(
                        "(strenc) skipping field in {:?}: is_undef() or is_null()",
                        global.get_name()
                    );
                    return None;
                }

                if !is_const_string_array(&arr) {
                    debug!(
                        "(strenc) skipping field in {:?}: is_const_string() false",
                        global.get_name()
                    );
                    return None;
                }

                let ty = arr.get_type();
                if ty.is_empty() || ty.len() <= 1 {
                    debug!(
                        "(strenc) skipping field in {:?}: too short (len={})",
                        global.get_name(),
                        ty.len()
                    );
                    return None;
                }

                // 校验通过，返回一个包含上下文的元组，方便后面加密逻辑使用
                // 这里的 stru 现在需要重新考虑，因为一个 global 可能对应多个字段
                Some((global, stru, field_idx, arr))
            })
        })
        .filter_map(|(global, stru, field_idx, arr)| {
            // 按原始元素宽度取出字节流（[N x i8]、[N x i16]、[N x i32]）
            let (s, elem_size) = array_as_const_string_bytes(&arr)?;

            let mut encoded_str = vec![0u8; s.len()];
            for (i, c) in s.iter().enumerate() {
                encoded_str[i] = c ^ key[i % key.len()];
            }

            Some((global, stru, field_idx, encoded_str, elem_size))
        })
        .filter_map(|(global, stru, field_idx, encoded_str, elem_size)| {
            let string = EncryptedGlobalValue::new(global, encoded_str.len() as u32, field_idx, is_lazy_mode)?;
            if let Some(stru) = stru {
                // Rust-like strings or C++ NTTP string
                // 多字段结构体：每个可加密字段独立经过这个闭包。重建必须基于
                // “当前”initializer（可能已含兄弟字段的密文），而不是收集阶段
                // 捕获的原始快照——否则后处理的字段会把先处理字段的密文覆盖回
                // 明文，而解密器对全部字段照常生成，运行期就会二次加密
                // （issue #96 与多字符串字段结构体损坏的根因）。
                let mut values: Vec<_> = global
                    .get_initializer()
                    .map(|cur| cur.into_struct_value().get_fields().collect())
                    .unwrap_or_else(|| stru.get_fields().collect());
                let new_const = rebuild_const_string(ctx, elem_size, &encoded_str);
                if let Some(field_idx) = field_idx {
                    values[field_idx as usize] = BasicValueEnum::ArrayValue(new_const);
                } else {
                    values[0] = BasicValueEnum::ArrayValue(new_const);
                }
                let stru = stru.get_type().const_named_struct(values.as_slice());
                global.set_initializer(&stru);
            } else {
                // C-like strings
                let new_const = rebuild_const_string(ctx, elem_size, &encoded_str);
                global.set_initializer(&new_const);
            }

            Some(string)
        })
        .collect();

    let decrypt_fn = add_decrypt_function(
        module,
        &format!("simd_xor_cipher_{}", rand::random::<u32>()),
        is_lazy_mode,
        cfg.inline_decrypt,
    )?;

    if string_global_values.iter().any(|string| !string.users.is_empty()) {
        // Lazy calls introduce memory accesses and synchronization in callers.
        module.invalidate_memory_attrs_for_volatile();
    }
    let mut startup = Vec::new();
    for string in &string_global_values {
        if string.users.is_empty() {
            startup.push(string);
            continue;
        }
        let len = ctx.i32_type().const_int(u64::from(string.str_len), false);
        string.emit_lazy(module, cfg, |builder, src, dst, flag| {
            builder.build_call(
                decrypt_fn,
                &[
                    src.into(),
                    dst.into(),
                    len.into(),
                    global_key.as_pointer_value().into(),
                    flag.into(),
                ],
                "",
            )?;
            Ok(())
        })?;
    }
    if !startup.is_empty() {
        emit_global_string_decryptor_ctor(module, &startup, decrypt_fn, global_key)?;
    }
    Ok(())
}

fn emit_global_string_decryptor_ctor<'a>(
    module: &mut Module<'a>,
    gs: &[&EncryptedGlobalValue<'a>],
    decrypt_fn: FunctionValue<'a>,
    global_key: GlobalValue,
) -> anyhow::Result<()> {
    let ctx = module.get_context();
    let i32_ty = ctx.i32_type();
    let i32_ptr = ptr_type!(ctx, i32_type);

    let decrypt_stub_ty = ctx.void_type().fn_type(&[], false);
    let decrypt_stub = module.add_function("simd_xor_decrypt_stub", decrypt_stub_ty, None);
    decrypt_stub.set_linkage(Linkage::Internal);

    let entry = ctx.append_basic_block(decrypt_stub, "entry");
    let builder = ctx.create_builder();

    builder.position_at_end(entry);
    for string in gs {
        let ptr = string.source(&builder)?;
        let len_val = i32_ty.const_int(string.str_len as u64, false);
        let key_ptr = global_key.as_pointer_value();
        let flag_ptr = i32_ptr.const_null(); // No flag for global timing
        builder.build_call(
            decrypt_fn,
            &[ptr.into(), ptr.into(), len_val.into(), key_ptr.into(), flag_ptr.into()],
            "",
        )?;
    }

    builder.build_return(None)?;

    let priority = 0; // Default priority
    module.append_to_global_ctors(decrypt_stub, priority);

    Ok(())
}

fn add_decrypt_function<'a>(
    module: &mut Module<'a>,
    name: &str,
    has_flag: bool,
    inline_fn: bool,
) -> anyhow::Result<FunctionValue<'a>> {
    // 密钥总是32字节的！必须是32字节的！
    // void @simd_xor_cipher(i8* src, i8* dst, i32 len, i8* key, i32* flag)
    let ctx = module.get_context();
    let i8_ty = ctx.i8_type();
    let i32_ty = ctx.i32_type();
    let i8_ptr = ptr_type!(ctx, i8_type);
    let i32_ptr = ptr_type!(ctx, i32_type);
    let vector_256 = i8_ty.vec_type(32);

    let fn_ty = i8_ptr.fn_type(
        &[
            i8_ptr.into(),
            i8_ptr.into(),
            i32_ty.into(),
            i8_ptr.into(),
            i32_ptr.into(),
        ],
        false,
    );
    let decrypt_fn = module.add_function(name, fn_ty, None);
    decrypt_fn.set_linkage(Linkage::Internal);

    if inline_fn {
        let inlinehint_attr = ctx.create_enum_attribute(Attribute::get_named_enum_kind_id("alwaysinline"), 0);
        decrypt_fn.add_attribute(AttributeLoc::Function, inlinehint_attr);
    }

    let entry = ctx.append_basic_block(decrypt_fn, "entry");
    let main_loop = ctx.append_basic_block(decrypt_fn, "main_loop");
    let key_prepare = ctx.append_basic_block(decrypt_fn, "key_prepare");
    let next = ctx.append_basic_block(decrypt_fn, "next");
    let check_rest = ctx.append_basic_block(decrypt_fn, "check_rest");
    let rest = ctx.append_basic_block(decrypt_fn, "rest");
    let exit = ctx.append_basic_block(decrypt_fn, "exit");

    let builder = ctx.create_builder();

    let src_ptr = decrypt_fn
        .get_nth_param(0)
        .map(|param| param.into_pointer_value())
        .ok_or_else(|| anyhow!("Failed to get source pointer parameter"))?;
    let dst_ptr = decrypt_fn
        .get_nth_param(1)
        .map(|param| param.into_pointer_value())
        .ok_or_else(|| anyhow!("Failed to get destination pointer parameter"))?;
    let len = decrypt_fn
        .get_nth_param(2)
        .map(|param| param.into_int_value())
        .ok_or_else(|| anyhow!("Failed to get length parameter"))?;
    let key_ptr = decrypt_fn
        .get_nth_param(3)
        .map(|param| param.into_pointer_value())
        .ok_or_else(|| anyhow!("Failed to get key pointer parameter"))?;
    let flag_ptr = decrypt_fn
        .get_nth_param(4)
        .map(|param| param.into_pointer_value())
        .ok_or_else(|| anyhow!("Failed to get flag pointer parameter"))?;

    builder.position_at_end(entry);
    let idx = builder.build_alloca(i32_ty, "idx")?;
    builder.build_store(idx, ctx.i32_type().const_zero())?;

    let finish = lazy::guard(&builder, decrypt_fn, has_flag.then_some(flag_ptr), key_prepare, exit)?;

    builder.position_at_end(key_prepare);
    let key_load_inst = builder.build_load2(vector_256, key_ptr, "key_vec")?;
    key_load_inst
        .as_instruction_value()
        .context("expected a key load")?
        .set_alignment(1)?;
    let key_vec = key_load_inst.into_vector_value();
    builder.build_unconditional_branch(main_loop)?;

    // 检查是否还有完整的32字节块
    builder.position_at_end(main_loop);
    let index = builder.build_load2(i32_ty, idx, "cur_idx")?.into_int_value();
    let tmp = builder.build_int_add(index, ctx.i32_type().const_int(31, false), "tmp")?;
    let cond = builder.build_int_compare(inkwell::IntPredicate::ULT, tmp, len, "cond")?;
    builder.build_conditional_branch(cond, next, check_rest)?;

    builder.position_at_end(next);
    let src_gep = builder.build_gep2(i8_ty, src_ptr, &[index], "src_gep")?;
    let src_load_inst = builder.build_load2(vector_256, src_gep, "src_vec")?;
    // GlobalOpt can otherwise evaluate the startup constructor, including
    // lazy fields with indirect users. Cover both vector and short inputs.
    let load = src_load_inst.as_instruction_value().context("expected a vector load")?;
    load.set_alignment(1)?;
    load.set_volatile(true)?;
    let src_vec = src_load_inst.into_vector_value();
    let xored_vec = builder.build_xor(src_vec, key_vec, "xored_vec")?;
    let dst_gep = builder.build_gep2(i8_ty, dst_ptr, &[index], "dst_gep")?;
    let store_inst = builder.build_store(dst_gep, xored_vec)?;
    store_inst
        .set_alignment(1)
        .map_err(|e| anyhow!("Failed to set alignment for store instruction: {}", e))?;

    let next_index = builder.build_int_add(index, ctx.i32_type().const_int(32, false), "next_index")?;
    builder.build_store(idx, next_index)?;
    builder.build_unconditional_branch(main_loop)?;

    builder.position_at_end(check_rest);
    // 查询是否有剩余的字节没有处理
    let index = builder.build_load2(i32_ty, idx, "")?.into_int_value();
    let cond = builder.build_int_compare(inkwell::IntPredicate::ULT, index, len, "cond2")?;
    builder.build_conditional_branch(cond, rest, finish)?;

    builder.position_at_end(rest);
    // 处理剩余的字节
    // for(;i<len;i++) output[i] = input[i] ^ key[i % 32];

    let src_gep = builder.build_gep2(i8_ty, src_ptr, &[index], "src_rest_gep")?;
    let ch = builder.build_load2(i8_ty, src_gep, "cur")?.into_int_value();
    ch.as_instruction_value()
        .context("expected a byte load")?
        .set_volatile(true)?;
    let key_index = builder.build_int_signed_rem(index, ctx.i32_type().const_int(32, false), "key_index")?;
    let key_gep = builder.build_gep2(i8_ty, key_ptr, &[key_index], "key_rest_gep")?;
    let key_ch = builder.build_load2(i8_ty, key_gep, "key_cur")?.into_int_value();
    let xored = builder.build_xor(ch, key_ch, "xored_rest")?;
    let dst_gep = builder.build_gep2(i8_ty, dst_ptr, &[index], "dst_rest_gep")?;
    builder.build_store(dst_gep, xored)?;

    let next_index = builder.build_int_add(index, ctx.i32_type().const_int(1, false), "next_index_rest")?;
    builder.build_store(idx, next_index)?;
    builder.build_unconditional_branch(check_rest)?;

    builder.position_at_end(exit);
    builder.build_return(Some(&dst_ptr))?;

    Ok(decrypt_fn)
}
