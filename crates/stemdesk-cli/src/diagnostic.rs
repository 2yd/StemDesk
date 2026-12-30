use serde_json::{Value, json};
use stemdesk_analyze::AnalyzeError;
use stemdesk_clap::ClapError;
use stemdesk_dsp::DspError;
use stemdesk_engine::EngineError;
use stemdesk_schema::SchemaError;

#[derive(Debug)]
pub struct Diagnostic {
    pub code: &'static str,
    pub details: Value,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code)
    }
}
impl std::error::Error for Diagnostic {}

pub fn failure(code: &'static str, details: Value, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Diagnostic { code, details }).context(message.into())
}

#[derive(Debug)]
pub struct EditPath(pub String);
impl std::fmt::Display for EditPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "editing {}", self.0)
    }
}

pub fn describe(err: &anyhow::Error) -> Value {
    let mut out = json!({"ok":false,"error":format!("{err:#}")});
    if let Some(path) = err.downcast_ref::<EditPath>() {
        out["path"] = json!(path.0);
    }
    let code = if let Some(d) = err.downcast_ref::<Diagnostic>() {
        if let Some(fields) = d.details.as_object() {
            out.as_object_mut().unwrap().extend(fields.clone());
        }
        d.code
    } else if let Some(e) = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<SchemaError>())
    {
        match e {
            SchemaError::OutOfRange {
                field,
                min,
                max,
                actual,
            } => {
                out["field"] = json!(field);
                out["expected"] = json!([min, max]);
                out["actual"] = json!(actual);
                "PARAM_OUT_OF_RANGE"
            }
            SchemaError::MissingAsset { path } | SchemaError::AssetError { path, .. } => {
                out["asset"] = json!(path);
                if matches!(e, SchemaError::MissingAsset { .. }) {
                    "MISSING_ASSET"
                } else {
                    "ASSET_ERROR"
                }
            }
            SchemaError::CycleDetected { path } => {
                out["cycle"] = json!(path);
                "CYCLE_DETECTED"
            }
            SchemaError::Io(_) => "IO_ERROR",
            SchemaError::Json(_) => "INVALID_PROJECT",
            SchemaError::UnsupportedFeature(_) => "UNSUPPORTED_FEATURE",
            SchemaError::Validation(_) => "VALIDATION_ERROR",
        }
    } else if err
        .chain()
        .any(|cause| cause.downcast_ref::<serde_json::Error>().is_some())
    {
        "INVALID_JSON"
    } else if err
        .chain()
        .any(|cause| cause.downcast_ref::<AnalyzeError>().is_some())
    {
        "ANALYZE_ERROR"
    } else if err
        .chain()
        .any(|cause| cause.downcast_ref::<DspError>().is_some())
    {
        "AUDIO_ERROR"
    } else if err
        .chain()
        .any(|cause| cause.downcast_ref::<ClapError>().is_some())
    {
        "PLUGIN_ERROR"
    } else if err
        .chain()
        .any(|cause| cause.downcast_ref::<std::io::Error>().is_some())
    {
        "IO_ERROR"
    } else if err
        .chain()
        .any(|cause| cause.downcast_ref::<EngineError>().is_some())
    {
        "ENGINE_ERROR"
    } else {
        "COMMAND_ERROR"
    };
    out["code"] = json!(code);
    out
}
