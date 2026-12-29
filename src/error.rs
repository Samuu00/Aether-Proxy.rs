use hyper::StatusCode;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum AetherError {
    #[error("WASM Runtime error: {0}")]
    WasmRuntime(String),

    #[error("Plugin execution failed")]
    PluginFailure,

    #[error("Network error: {0}")]
    Network(#[from] hyper_util::client::legacy::Error),

    #[error("Request timeout")]
    Timeout,

    #[error("Configuration error: {0}")]
    Config(String),

    /// Richiesta che il proxy rifiuta di inoltrare.
    #[error("Request rejected ({0}): {1}")]
    Rejected(StatusCode, &'static str),
}

impl AetherError {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Network(_) => StatusCode::BAD_GATEWAY,
            Self::WasmRuntime(_) | Self::PluginFailure | Self::Config(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Rejected(status, _) => *status,
        }
    }
}
