use thiserror::Error;

#[derive(Error, Debug)]
pub enum AetherError {
    #[error("WASM Runtime error: {0}")]
    WasmRuntime(String),

    #[error("Plugin execution failed")]
    PluginFailure,

    #[error("Network error: {0}")]
    Network(#[from] hyper::Error),

    #[error("Request timeout")]
    Timeout,

    #[error("Configuration error: {0}")]
    Config(String),
}