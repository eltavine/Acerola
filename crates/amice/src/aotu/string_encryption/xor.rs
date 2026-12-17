use super::{
    EncryptedGlobalValue, StringEncryptionAlgo, array_as_const_string_bytes, global_has_unsupported_user,
    is_const_string_array, lazy, rebuild_const_string,
};
use crate::config::{StringDecryptTiming as DecryptTiming, StringEncryptionConfig};
use amice_llvm::inkwell2::{BuilderExt, ModuleExt};
use amice_llvm::ptr_type;
use amice_plugin::inkwell;
use amice_plugin::inkwell::AddressSpace;
use amice_plugin::inkwell::attributes::{Attribute, AttributeLoc};
use amice_plugin::inkwell::module::Linkage;
use amice_plugin::inkwell::values::{BasicValue, BasicValueEnum};
use inkwell::module::Module;
use inkwell::values::FunctionValue;
use log::{Level, debug, info, log_enabled, warn};

#[derive(Default)]
pub(super) struct XorAlgo;

impl StringEncryptionAlgo for XorAlgo {
    fn initialize(&mut self, _cfg: &StringEncryptionConfig, _module: &mut Module<'_>) -> anyhow::Result<()> {
        Ok(())
    }

    fn do_string_encrypt(&mut self, cfg: &StringEncryptionConfig, module: &mut Module<'_>) -> anyhow::Result<()> {
        do_handle(cfg, module)
    }
}

fn do_handle<'a>(cfg: &StringEncryptionConfig, module: &mut Module<'a>) -> anyhow::Result<()> {
    let ctx = module.get_context();

    let is_lazy_mode = matches!(cfg.timing, DecryptTiming::Lazy);

    let all_globals: Vec<_> = module.get_globals().collect();
    if log_enabled!(Level::Debug) {
        info!("(strenc) total globals in module: {}", all_globals.len());
        for g in &all_globals {
            info!("(strenc) global in module: {:?}", g.get_name());
        }
    }

    let string_global_values: Vec<EncryptedGlobalValue<'a>> = all_globals
        .into_iter()
        .inspect(|global| {
            if log_enabled!(Level::Debug) {
                info!(
                    "(strenc) checking global: {:?}, linkage: {:?}",
                    global.get_name(),
                    global.get_linkage()
                );
            }
        })
        .filter(|global| !matches!(global.get_linkage(), Linkage::External))
        .filter(|global| {
            let name_ok = !cfg.only_dot_str || global.get_name().to_str().is_ok_and(|s| s.starts_with(".str"));
            let section_ok = global
                .get_section()
                .is_none_or(|section| section.to_str() != Ok("llvm.metadata"));
            if !name_ok && log_enabled!(Level::Debug) {
                info!(
                    "(strenc) skipping {:?}: name filter (only_dot_str={})",
                    global.get_name(),
                    cfg.only_dot_str
                );
            }
            if !section_ok && log_enabled!(Level::Debug) {
                info!("(strenc) skipping {:?}: section filter", global.get_name());
            }
            name_ok && section_ok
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

            if log_enabled!(Level::Debug) {
                info!(
                    "Will process string {:?}: {}, len = {}",
                    global,
                    hex::encode(&s),
                    s.len()
                )
            }

            let mut encoded_str = s;
            for byte in encoded_str.iter_mut() {
                *byte ^= 0xAA;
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

    if log_enabled!(Level::Debug) {
        debug!("strings count: {}", string_global_values.len());
    }

    // 统一解密函数
    let decrypt_fn = add_decrypt_function(
        module,
        &format!("__amice__decrypt_strings_{}__", rand::random::<u32>()),
        is_lazy_mode,
        cfg.inline_decrypt, // 这个inline虽然是设置`总是`，但是不一定成功？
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
            builder.build_call(decrypt_fn, &[src.into(), len.into(), flag.into(), dst.into()], "")?;
            Ok(())
        })?;
    }
    if !startup.is_empty() {
        emit_global_string_decryptor_ctor(module, &startup, decrypt_fn)?;
    }
    Ok(())
}

fn emit_global_string_decryptor_ctor<'a>(
    module: &mut Module<'a>,
    global_strings: &[&EncryptedGlobalValue<'a>],
    decrypt_fn: FunctionValue<'a>,
) -> anyhow::Result<()> {
    let ctx = module.get_context();
    let i32_ty = ctx.i32_type();
    let i32_ptr = ptr_type!(ctx, i32_type);

    let decrypt_stub_ty = ctx.void_type().fn_type(&[], false);
    let decrypt_stub = module.add_function("decrypt_strings_stub", decrypt_stub_ty, None);
    decrypt_stub.set_linkage(Linkage::Internal);

    let entry = ctx.append_basic_block(decrypt_stub, "entry");
    let builder = ctx.create_builder();

    builder.position_at_end(entry);
    for string in global_strings {
        let ptr = string.source(&builder)?;
        let len_val = i32_ty.const_int(string.str_len as u64, false);
        let flag_ptr = i32_ptr.const_null();
        let dst = ptr;
        builder.build_call(
            decrypt_fn,
            &[ptr.into(), len_val.into(), flag_ptr.into(), dst.into()],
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
    let ctx = module.get_context();
    let i8_ty = ctx.i8_type();
    let i32_ty = ctx.i32_type();
    let i8_ptr = ptr_type!(ctx, i8_type);
    let i32_ptr = ptr_type!(ctx, i32_type);

    // void decrypt_strings(i8* str, i32 len, i32* flag, i8* dst)
    let fn_ty = ctx
        .void_type()
        .fn_type(&[i8_ptr.into(), i32_ty.into(), i32_ptr.into(), i8_ptr.into()], false);

    let decrypt_fn = module.add_function(name, fn_ty, None);
    decrypt_fn.set_linkage(Linkage::Internal);
    if inline_fn {
        warn!("(strenc) using inline decryption function, this may increase binary size.");
        let inlinehint_attr = ctx.create_enum_attribute(Attribute::get_named_enum_kind_id("alwaysinline"), 0);
        decrypt_fn.add_attribute(AttributeLoc::Function, inlinehint_attr);
    }

    let prepare = ctx.append_basic_block(decrypt_fn, "prepare");
    let entry = ctx.append_basic_block(decrypt_fn, "entry");
    let body = ctx.append_basic_block(decrypt_fn, "body");
    let next = ctx.append_basic_block(decrypt_fn, "next");
    let exit = ctx.append_basic_block(decrypt_fn, "exit");

    let ptr = decrypt_fn
        .get_nth_param(0)
        .map(|param| param.into_pointer_value())
        .ok_or_else(|| anyhow::anyhow!("Failed to get pointer parameter"))?;
    let len = decrypt_fn
        .get_nth_param(1)
        .map(|param| param.into_int_value())
        .ok_or_else(|| anyhow::anyhow!("Failed to get length parameter"))?;
    let flag_ptr = decrypt_fn
        .get_nth_param(2)
        .map(|param| param.into_pointer_value())
        .ok_or_else(|| anyhow::anyhow!("Failed to get flag parameter"))?;
    let dst_ptr = decrypt_fn
        .get_nth_param(3)
        .map(|param| param.into_pointer_value())
        .ok_or_else(|| anyhow::anyhow!("Failed to get source pointer parameter"))?;

    let builder = ctx.create_builder();
    builder.position_at_end(prepare);

    let finish = lazy::guard(&builder, decrypt_fn, has_flag.then_some(flag_ptr), entry, exit)?;

    builder.position_at_end(entry);
    let idx = builder.build_alloca(i32_ty, "idx")?;
    builder.build_store(idx, ctx.i32_type().const_zero())?;
    builder.build_unconditional_branch(body)?;

    builder.position_at_end(body);
    let index = builder.build_load2(i32_ty, idx, "cur_idx")?.into_int_value();
    let cond = builder.build_int_compare(inkwell::IntPredicate::ULT, index, len, "cond")?;
    builder.build_conditional_branch(cond, next, finish)?;

    builder.position_at_end(next);

    // 从源地址读取
    let src_gep = builder.build_gep2(i8_ty, ptr, &[index], "src_gep")?;
    let ch = builder.build_load2(i8_ty, src_gep, "cur")?.into_int_value();
    if let Some(load_inst) = ch.as_instruction_value() {
        // Keep the deterministic XOR loop opaque to GlobalOpt. Otherwise LLVM
        // can execute a global decryptor during compilation, restore the
        // plaintext initializer, and remove llvm.global_ctors.
        load_inst.set_volatile(true)?;
    }
    // 解密
    let xor_ch = i8_ty.const_int(0xAA, false);
    let xored = builder.build_xor(ch, xor_ch, "new")?;
    // 写入目标地址（栈上）
    let dst_gep = builder.build_gep2(i8_ty, dst_ptr, &[index], "dst_gep")?;
    let store_inst = builder.build_store(dst_gep, xored)?;
    store_inst.set_volatile(true)?;

    let next_index = builder.build_int_add(index, ctx.i32_type().const_int(1, false), "")?;
    builder.build_store(idx, next_index)?;
    builder.build_unconditional_branch(body)?;

    builder.position_at_end(exit);
    builder.build_return(None)?;

    Ok(decrypt_fn)
}
