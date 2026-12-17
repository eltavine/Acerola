//! One transaction per registered Amice pass. Only validated IR reaches LLVM's pipeline.
mod integer;

use amice_llvm::inkwell2::ModuleExt;
use amice_plugin::{ModuleAnalysisManager, PreservedAnalyses, inkwell::module::Module};
use anyhow::{Context, Result, ensure};

fn stage<'ctx>(
    name: &str,
    original: &Module<'ctx>,
    transform: impl FnOnce(&mut Module<'ctx>) -> Result<PreservedAnalyses>,
) -> Result<Option<Module<'ctx>>> {
    ensure!(original.is_materialized(), "cannot clone a lazy LLVM module");
    original
        .verify()
        .map_err(|e| anyhow::anyhow!("invalid input IR: {e}"))?;
    // Inkwell's Clone verifies again and panics on failure. The input is already checked.
    // SAFETY: the fully materialized source is live, and LLVM transfers ownership of the clone.
    let mut candidate = unsafe {
        let ptr = amice_plugin::inkwell::llvm_sys::core::LLVMCloneModule(original.as_mut_ptr());
        ensure!(!ptr.is_null(), "LLVMCloneModule failed");
        Module::new(ptr)
    };
    if matches!(
        transform(&mut candidate).context("transformation failed")?,
        PreservedAnalyses::All
    ) {
        return Ok(None);
    }
    candidate
        .verify()
        .map_err(|e| anyhow::anyhow!("invalid output IR: {e}"))?;
    original.check_candidate(&candidate).map_err(anyhow::Error::msg)?;
    let coverage = integer::compare(original, &candidate)?;
    log::debug!("({name}) integer validation {coverage:?}");
    Ok(Some(candidate))
}

pub(crate) fn run<'ctx>(
    name: &str,
    module: &mut Module<'ctx>,
    manager: &ModuleAnalysisManager,
    transform: impl FnOnce(&mut Module<'ctx>) -> Result<PreservedAnalyses>,
) -> PreservedAnalyses {
    // On unwind the owned candidate drops before the plugin's panic policy runs.
    let candidate = match stage(name, module, transform) {
        Ok(Some(candidate)) => candidate,
        Ok(None) => return PreservedAnalyses::All,
        Err(error) => {
            let message = format!("({name}) transaction rolled back: {error:#}");
            if std::env::var("AMICE_VALIDATION_POLICY").is_ok_and(|value| value.eq_ignore_ascii_case("error")) {
                module.emit_error(&message);
            } else {
                log::error!("{message}");
            }
            return PreservedAnalyses::All;
        },
    };
    // SAFETY: the pass has returned, releasing all instruction handles. Clear
    // old analyses before deleting their IR. No fallible pass code runs here.
    unsafe {
        manager.clear_before_replacement(module);
        module.commit_candidate(candidate);
    }
    log::info!("({name}) pass done");
    PreservedAnalyses::None
}

#[cfg(test)]
mod tests;
