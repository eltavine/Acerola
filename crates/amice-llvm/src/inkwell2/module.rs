use crate::annotate::read_function_annotate;
use crate::ffi;
use crate::ffi::ArgReplacement;
use crate::inkwell2::LLVMValueRefExt;
use inkwell::llvm_sys::prelude::{LLVMModuleRef, LLVMValueRef};
use inkwell::module::Module;
use inkwell::values::{AsValueRef, FunctionValue, GlobalValue};

pub trait ModuleExt<'ctx> {
    fn emit_error(&self, message: &str);
    /// Clone a verified, fully materialized module including its block addresses.
    ///
    /// # Safety
    /// The source must be fully materialized and pass LLVM verification.
    unsafe fn clone_candidate(&self) -> Option<Module<'ctx>>;
    fn is_materialized(&self) -> bool;
    fn check_candidate(&self, candidate: &Module<'ctx>) -> Result<(), String>;
    /// Replace this module's IR while retaining its host-owned address.
    ///
    /// # Safety
    /// Both modules must be materialized, verified and in the same context.
    /// No handles or cached analyses of the original contents may survive.
    unsafe fn commit_candidate(&mut self, candidate: Module<'ctx>);

    fn invalidate_memory_attrs_for_volatile(&mut self);
    fn append_to_global_ctors(&mut self, function: FunctionValue, priority: i32);

    fn append_to_used(&mut self, value: GlobalValue);

    fn append_to_compiler_used(&mut self, value: GlobalValue);

    fn read_function_annotate(&mut self, func: FunctionValue<'ctx>) -> Result<Vec<String>, &'static str>;

    #[cfg(not(feature = "android-ndk"))]
    unsafe fn specialize_function_by_args(
        &self,
        original_func: FunctionValue<'ctx>,
        args: &[(u32, LLVMValueRef)],
    ) -> Result<FunctionValue<'ctx>, &'static str>;
}

impl<'ctx> ModuleExt<'ctx> for Module<'ctx> {
    fn emit_error(&self, message: &str) {
        // SAFETY: LLVM consumes the borrowed bytes during the diagnostic call.
        unsafe { ffi::amice_module_emit_error(self.as_mut_ptr(), message.as_ptr(), message.len()) };
    }

    unsafe fn clone_candidate(&self) -> Option<Module<'ctx>> {
        // SAFETY: the caller guarantees a valid source. LLVM transfers the new module to us.
        let ptr = unsafe { ffi::amice_module_clone_candidate(self.as_mut_ptr()) };
        (!ptr.is_null()).then(|| unsafe { Module::new(ptr) })
    }

    fn is_materialized(&self) -> bool {
        unsafe { ffi::amice_module_is_materialized(self.as_mut_ptr()) }
    }

    fn check_candidate(&self, candidate: &Module<'ctx>) -> Result<(), String> {
        // SAFETY: both modules are borrowed for a read-only comparison. The
        // diagnostic belongs to the LLVM shim and is copied before release.
        unsafe {
            let message = ffi::amice_module_check_candidate(self.as_mut_ptr(), candidate.as_mut_ptr());
            if message.is_null() {
                return Ok(());
            }
            let reason = std::ffi::CStr::from_ptr(message).to_string_lossy().into_owned();
            ffi::amice_free_string(message);
            Err(reason)
        }
    }

    unsafe fn commit_candidate(&mut self, candidate: Module<'ctx>) {
        unsafe { ffi::amice_module_commit_candidate(self.as_mut_ptr(), candidate.as_mut_ptr()) };
    }

    fn invalidate_memory_attrs_for_volatile(&mut self) {
        unsafe { ffi::amice_module_invalidate_memory_attrs_for_volatile(self.as_mut_ptr()) }
    }
    fn append_to_global_ctors(&mut self, function: FunctionValue, priority: i32) {
        unsafe {
            ffi::amice_module_append_to_global_ctors(
                self.as_mut_ptr() as LLVMModuleRef,
                function.as_value_ref() as LLVMValueRef,
                priority,
            );
        }
    }

    fn append_to_used(&mut self, value: GlobalValue) {
        unsafe {
            ffi::amice_module_append_to_used(self.as_mut_ptr() as LLVMModuleRef, value.as_value_ref() as LLVMValueRef);
        }
    }

    fn append_to_compiler_used(&mut self, value: GlobalValue) {
        unsafe {
            ffi::amice_module_append_to_compiler_used(
                self.as_mut_ptr() as LLVMModuleRef,
                value.as_value_ref() as LLVMValueRef,
            );
        }
    }

    fn read_function_annotate(&mut self, func: FunctionValue<'ctx>) -> Result<Vec<String>, &'static str> {
        read_function_annotate(self, func)
    }

    #[cfg(not(feature = "android-ndk"))]
    unsafe fn specialize_function_by_args(
        &self,
        original_func: FunctionValue<'ctx>,
        args: &[(u32, LLVMValueRef)],
    ) -> Result<FunctionValue<'ctx>, &'static str> {
        if original_func.is_null() {
            return Err("Null pointer");
        }

        let arg_replacements: Vec<ArgReplacement> = args
            .iter()
            .map(|(index, constant)| ArgReplacement {
                index: *index,
                constant: *constant,
            })
            .collect();

        let result = unsafe {
            ffi::amice_module_specialize_function(
                original_func.as_value_ref() as LLVMValueRef,
                self.as_mut_ptr() as LLVMModuleRef,
                arg_replacements.as_ptr(),
                arg_replacements.len() as u32,
            )
        };

        if result.is_null() {
            Err("Specialization failed")
        } else {
            result
                .into_function_value()
                .ok_or("Specialization failed: invalid function value")
        }
    }
}
