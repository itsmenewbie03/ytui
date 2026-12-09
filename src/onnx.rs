//! Process-wide ONNX Runtime environment shared by analysis models.

use std::sync::OnceLock;

static ENVIRONMENT: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

pub fn environment() -> Result<ort::environment::Environment, String> {
    ENVIRONMENT
        .get_or_init(|| {
            ort::init()
                .build()
                .map_err(|error| format!("could not start ONNX Runtime: {error}"))
        })
        .clone()
}
