use thiserror::Error;

#[derive(Debug, Error)]
pub enum SchemaError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Validation error: {0}")]
    Validation(String),

    #[error("{field}: expected {min}..={max}, got {actual}")]
    OutOfRange {
        field: String,
        min: f64,
        max: f64,
        actual: f64,
    },

    #[error("Missing asset: {path}")]
    MissingAsset { path: String },

    #[error("Asset error ({path}): {message}")]
    AssetError { path: String, message: String },

    #[error("Cycle detected in routing/modulation graph: {}", path.join(" -> "))]
    CycleDetected { path: Vec<String> },

    #[error("Unsupported feature: {0}")]
    UnsupportedFeature(String),
}

impl SchemaError {
    pub fn validation(msg: impl Into<String>) -> Self {
        Self::Validation(msg.into())
    }
}
