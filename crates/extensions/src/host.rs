use wasm_metadata::{Metadata, Payload};
use wasmtime::{Engine, component::Component};

use std::sync::Arc;

use nero_keyvalue_ttl::{KeyValueTTLCtx, Store};
use nero_portal::{CallbackTransport, Interaction, Opener, PortalCtx};

use crate::extension::{ExtensionCtx, WasmExtension};

#[derive(Default)]
pub struct ExtensionOptions {
    ctx: ExtensionCtx,
}

impl ExtensionOptions {
    pub fn with_keyvalue(mut self, store: Arc<dyn Store>) -> Self {
        self.ctx.keyvalue = Some(KeyValueTTLCtx::new(store));
        self
    }

    pub fn with_portal(
        mut self,
        interaction: Arc<dyn Interaction>,
        opener: Arc<dyn Opener>,
        callbacks: Arc<dyn CallbackTransport>,
    ) -> Self {
        self.ctx.portal = Some(PortalCtx::new(interaction, opener, callbacks));
        self
    }

    pub fn with_max_memory(mut self, bytes: usize) -> Self {
        self.ctx.max_memory_bytes = Some(bytes);
        self
    }
}

impl From<ExtensionOptions> for ExtensionCtx {
    fn from(options: ExtensionOptions) -> Self {
        options.ctx
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmHostConfig {
    pub cache_enabled: bool,
}

impl Default for WasmHostConfig {
    fn default() -> Self {
        Self {
            cache_enabled: true,
        }
    }
}

pub struct WasmHost {
    engine: Engine,
}

impl Default for WasmHost {
    fn default() -> Self {
        Self::new(WasmHostConfig::default()).expect("default wasmtime engine configuration")
    }
}

impl WasmHost {
    pub fn new(host_config: WasmHostConfig) -> anyhow::Result<Self> {
        let mut config = wasmtime::Config::new();
        config.wasm_component_model(true);
        config.wasm_component_model_async(true);
        if host_config.cache_enabled {
            match wasmtime::Cache::from_file(None) {
                Ok(cache) => {
                    config.cache(Some(cache));
                }
                Err(error) => {
                    tracing::warn!(%error, "failed to initialize wasmtime compilation cache");
                }
            }
        }
        Ok(Self {
            engine: wasmtime::Engine::new(&config)?,
        })
    }

    #[tracing::instrument(skip_all, fields(bytes = bytes.len()), err)]
    pub fn inspect(bytes: &[u8]) -> anyhow::Result<Metadata> {
        tracing::debug!("inspecting component");

        match Payload::from_binary(bytes)? {
            Payload::Component { metadata, .. } => {
                tracing::debug!("component inspected");
                Ok(metadata)
            }
            Payload::Module(_) => anyhow::bail!("unsupported wasm module"),
        }
    }

    #[tracing::instrument(
        skip_all,
        fields(bytes = wasm_bytes.len(), extension, wit_version),
        err
    )]
    pub fn load_extension(
        &self,
        wasm_bytes: &[u8],
        options: ExtensionOptions,
    ) -> anyhow::Result<WasmExtension> {
        tracing::debug!(
            keyvalue = options.ctx.keyvalue.is_some(),
            portal = options.ctx.portal.is_some(),
            "loading extension"
        );

        let metadata = match Payload::from_binary(wasm_bytes)? {
            Payload::Component { metadata, .. } => metadata,
            Payload::Module(..) => anyhow::bail!("unsupported wasm module"),
        };
        if let (Some(name), Some(version)) = (&metadata.name, &metadata.version) {
            tracing::Span::current().record("extension", format!("{name}@{version}"));
        }
        let version = WasmExtension::get_version(wasm_bytes)?;
        tracing::Span::current().record("wit_version", tracing::field::display(&version));
        tracing::debug!("compiling component");
        let component =
            Component::new(&self.engine, wasm_bytes).map_err(|error| anyhow::anyhow!("{error}"))?;
        tracing::debug!("component compiled");

        let extension = WasmExtension::instantiate(version, &component, metadata, options.into())?;
        tracing::debug!(tracker = extension.supports_tracker(), "extension loaded");

        Ok(extension)
    }
}
