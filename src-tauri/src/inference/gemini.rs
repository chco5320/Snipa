//! Google Gemini REST streaming (`streamGenerateContent?alt=sse`): images and native video
//! (inline base64; Files API for clips too large to inline). Owner: WS-3.

use super::{InferenceProvider, ProviderError};
use std::sync::Arc;

/// `base_url` is normally `Endpoints::gemini`.
pub fn new(_api_key: String, _base_url: String) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    todo!("WS-3")
}
