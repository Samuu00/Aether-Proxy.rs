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

impl AetherError {
    pub fn status(&self) -> hyper::StatusCode {
        use hyper::StatusCode;
        match self {
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Network(_) => StatusCode::BAD_GATEWAY,
            Self::WasmRuntime(_) | Self::PluginFailure | Self::Config(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}