//! Optional CLI bridge (`claude -p`, `gemini`): subscription auth without API keys. Images are
//! written to a temp folder and referenced by path; stdout is streamed. Owner: WS-3.

use super::{InferenceProvider, ProviderError};
use crate::ipc::CliTool;
use std::sync::Arc;

pub fn new(_tool: CliTool, _model: String) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    todo!("WS-3")
}

/// Is the CLI executable on PATH?
pub fn available(_tool: CliTool) -> bool {
    todo!("WS-3")
}
