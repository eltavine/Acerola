use crate::config::bool_var;
use crate::config::eloquent_config::EloquentConfigParser;
use crate::pass_registry::{EnvOverlay, FunctionAnnotationsOverlay};
use amice_llvm::inkwell2::ModuleExt;
use amice_plugin::inkwell::module::Module;
use amice_plugin::inkwell::values::FunctionValue;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomCallingConvConfig {
    pub enable: bool,
    #[serde(skip)]
    pub(crate) random: bool,
}

impl Default for CustomCallingConvConfig {
    fn default() -> Self {
        Self {
            enable: true,
            random: false,
        }
    }
}

impl EnvOverlay for CustomCallingConvConfig {
    fn overlay_env(&mut self) {
        if std::env::var("AMICE_CUSTOM_CALLING_CONV").is_ok() {
            self.enable = bool_var("AMICE_CUSTOM_CALLING_CONV", self.enable);
        }
    }
}

impl FunctionAnnotationsOverlay for CustomCallingConvConfig {
    type Config = CustomCallingConvConfig;

    fn overlay_annotations<'a>(
        &self,
        module: &mut Module<'a>,
        function: FunctionValue<'a>,
    ) -> anyhow::Result<Self::Config> {
        let annotations_expr = module
            .read_function_annotate(function)
            .map_err(|e| anyhow::anyhow!("read function annotations failed: {}", e))?
            .join(" ");

        let mut parser = EloquentConfigParser::new();
        parser
            .parse(&annotations_expr)
            .map_err(|e| anyhow::anyhow!("parse function annotations failed: {}", e))?;

        // The default enables legacy bare annotations only. A missing selector
        // must never opt an entire translation unit into a different ABI.
        let explicit = parser
            .get_bool("custom_calling_conv")
            .or_else(|| parser.get_bool("custom_cc"))
            .or_else(|| parser.get_bool("customcc"));
        let random = parser.get_bool("random_calling_conv");
        let legacy = annotations_expr
            .split(|c: char| c.is_whitespace() || c == ',')
            .any(|token| token == "custom_calling_conv");
        Ok(Self {
            enable: explicit.or(random).unwrap_or(self.enable && legacy),
            random: explicit.is_none() && random == Some(true),
        })
    }
}
