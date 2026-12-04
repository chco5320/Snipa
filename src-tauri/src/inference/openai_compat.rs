//! OpenAI-compatible `/chat/completions` streaming: Hermes Agent gateways, OpenRouter, OpenAI,
//! Ollama, LM Studio. The API key is optional (local servers). Owner: WS-3.

use super::{InferenceProvider, ProviderError};
use std::sync::Arc;

pub fn new(_base_url: String, _api_key: Option<String>) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    todo!("WS-3")
}
