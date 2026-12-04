//! Anthropic Messages API streaming with prompt caching on the protocol (system prompt).
//! Image-only: recordings arrive as a keyframe storyboard. Owner: WS-3.

use super::{InferenceProvider, ProviderError};
use std::sync::Arc;

/// `base_url` is normally `Endpoints::claude`.
pub fn new(_api_key: String, _base_url: String) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    todo!("WS-3")
}
