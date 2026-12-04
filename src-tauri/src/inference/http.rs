//! The shared HTTP client and the error mapping every API provider uses.

use std::error::Error as _;
use std::sync::OnceLock;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{is_loopback_url, ProviderError};

/// Statuses worth one or two quick retries before the user sees an error: the server never
/// started an answer, so nothing is billed twice. 529 is Anthropic's `overloaded_error`.
const RETRYABLE_STATUSES: [u16; 5] = [500, 502, 503, 504, 529];
const RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(250), Duration::from_millis(750)];
/// Error bodies are small JSON documents; never buffer more than this of one.
const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_ERROR_MESSAGE_CHARS: usize = 300;

fn builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!("Snipa/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        // No overall timeout: answers stream for as long as they take. This only bounds the
        // silence between two reads (thinking models can be quiet for a while).
        .read_timeout(Duration::from_secs(120))
        // Keep connections warm between captures so a request skips TCP + TLS (PRD §11.1).
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(8)
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .http2_keep_alive_interval(Duration::from_secs(20))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
        .http2_adaptive_window(true)
}

fn shared(cell: &'static OnceLock<Result<reqwest::Client, String>>, direct: bool) -> Result<&'static reqwest::Client, ProviderError> {
    cell.get_or_init(|| {
        let mut b = builder();
        if direct {
            // Loopback traffic must never leave the machine: no proxy, and no redirect that
            // could bounce a Local-Only request to another host.
            b = b.no_proxy().redirect(reqwest::redirect::Policy::none());
        }
        b.build().map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(|e| ProviderError::Other(format!("could not start the HTTP client: {e}")))
}

/// The one pooled client for cloud endpoints (system proxy honoured).
pub(crate) fn client() -> Result<&'static reqwest::Client, ProviderError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    shared(&CLIENT, false)
}

/// The pooled client for loopback endpoints (Ollama, LM Studio): bypasses any proxy.
pub(crate) fn direct_client() -> Result<&'static reqwest::Client, ProviderError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    shared(&CLIENT, true)
}

pub(crate) fn client_for(url: &str) -> Result<&'static reqwest::Client, ProviderError> {
    if is_loopback_url(url) {
        direct_client()
    } else {
        client()
    }
}

/// A transport failure as `Network`, with the cause chain but never the URL.
pub(crate) fn network_error(error: reqwest::Error) -> ProviderError {
    let error = error.without_url();
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !text.is_empty() && !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = cause.source();
    }
    ProviderError::Network(message)
}

/// The human message inside a provider's JSON error body. Understands the shapes in use:
/// `{"error":{"message":..}}` (Anthropic, Gemini, OpenAI, OpenRouter), a one-element array of
/// that (Gemini streams), `{"error":"text"}` (Ollama), `{"message":..}` and `{"detail":..}`.
pub(crate) fn extract_error_message(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    error_message_from_value(&value)
}

pub(crate) fn error_message_from_value(value: &serde_json::Value) -> Option<String> {
    let value = match value {
        serde_json::Value::Array(items) => items.first()?,
        other => other,
    };
    let text = match value.get("error") {
        Some(serde_json::Value::String(text)) => Some(text.as_str()),
        Some(error @ serde_json::Value::Object(_)) => error.get("message").and_then(|m| m.as_str()),
        _ => None,
    }
    .or_else(|| value.get("message").and_then(|m| m.as_str()))
    .or_else(|| value.get("detail").and_then(|m| m.as_str()))?;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(match text.char_indices().nth(MAX_ERROR_MESSAGE_CHARS) {
        Some((cut, _)) => format!("{}...", &text[..cut]),
        None => text.to_string(),
    })
}

/// Map a failed HTTP status plus its body to a `ProviderError`: 401 / 403 -> `Auth`,
/// 429 -> `RateLimited`, anything else -> `Http` carrying the provider's own message (or the
/// status text when the body has none; never the raw body).
pub(crate) fn status_error(status: u16, body: &str) -> ProviderError {
    match status {
        401 | 403 => ProviderError::Auth,
        429 => ProviderError::RateLimited,
        _ => ProviderError::Http {
            status,
            message: extract_error_message(body).unwrap_or_else(|| {
                reqwest::StatusCode::from_u16(status)
                    .ok()
                    .and_then(|s| s.canonical_reason())
                    .unwrap_or("request failed")
                    .to_string()
            }),
        },
    }
}

/// Read at most `MAX_ERROR_BODY` of a response body as text (lossy).
pub(crate) async fn read_error_body(mut response: reqwest::Response) -> String {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let room = MAX_ERROR_BODY.saturating_sub(body.len());
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if body.len() >= MAX_ERROR_BODY {
            break;
        }
    }
    String::from_utf8_lossy(&body).into_owned()
}

/// Sleep that gives up as soon as `cancel` fires.
pub(crate) async fn sleep_or_cancel(duration: Duration, cancel: &CancellationToken) -> Result<(), ProviderError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ProviderError::Cancelled),
        _ = tokio::time::sleep(duration) => Ok(()),
    }
}

/// Send the request `make` builds and return the response once its status is a success.
/// Cancellable at every await. Overloaded / 5xx answers are retried briefly; other statuses
/// come back through `to_error(status, body)` and transport failures as `Network`.
pub(crate) async fn send<F, E>(make: F, cancel: &CancellationToken, to_error: E) -> Result<reqwest::Response, ProviderError>
where
    F: Fn() -> reqwest::RequestBuilder,
    E: Fn(u16, &str) -> ProviderError,
{
    let mut attempt = 0usize;
    loop {
        let sent = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            sent = make().send() => sent,
        };
        let retry_delay = RETRY_DELAYS.get(attempt).copied();
        match sent {
            Ok(response) if response.status().is_success() => return Ok(response),
            Ok(response) => {
                let status = response.status().as_u16();
                if let (true, Some(delay)) = (RETRYABLE_STATUSES.contains(&status), retry_delay) {
                    drop(response);
                    sleep_or_cancel(delay, cancel).await?;
                } else {
                    let body = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                        body = read_error_body(response) => body,
                    };
                    return Err(to_error(status, &body));
                }
            }
            // No retry: a refused or unroutable connection (a local server that is not running,
            // no network) fails the same way a moment later, and each attempt can take seconds.
            Err(error) => return Err(network_error(error)),
        }
        attempt += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_messages_from_every_provider_shape() {
        let anthropic = r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: must be positive"},"request_id":"req_1"}"#;
        assert_eq!(extract_error_message(anthropic).as_deref(), Some("max_tokens: must be positive"));
        let gemini = r#"{"error":{"code":400,"message":"Invalid JSON payload received.","status":"INVALID_ARGUMENT"}}"#;
        assert_eq!(extract_error_message(gemini).as_deref(), Some("Invalid JSON payload received."));
        let gemini_array = r#"[{"error":{"code":503,"message":"The model is overloaded.","status":"UNAVAILABLE"}}]"#;
        assert_eq!(extract_error_message(gemini_array).as_deref(), Some("The model is overloaded."));
        let ollama = r#"{"error":"model 'llava' not found"}"#;
        assert_eq!(extract_error_message(ollama).as_deref(), Some("model 'llava' not found"));
        assert_eq!(extract_error_message(r#"{"message":"No endpoints found"}"#).as_deref(), Some("No endpoints found"));
        assert_eq!(extract_error_message(r#"{"detail":"Not Found"}"#).as_deref(), Some("Not Found"));
        assert_eq!(extract_error_message("<html>502 Bad Gateway</html>"), None);
        assert_eq!(extract_error_message(r#"{"error":{"message":"  "}}"#), None);
    }

    #[test]
    fn long_messages_are_cut_on_a_char_boundary() {
        let body = serde_json::json!({ "error": { "message": "é".repeat(1000) } }).to_string();
        let message = extract_error_message(&body).unwrap();
        assert_eq!(message.chars().count(), MAX_ERROR_MESSAGE_CHARS + 3);
        assert!(message.ends_with("..."));
    }

    #[test]
    fn maps_statuses_precisely() {
        assert_eq!(status_error(401, "{}"), ProviderError::Auth);
        assert_eq!(status_error(403, r#"{"error":{"message":"nope"}}"#), ProviderError::Auth);
        assert_eq!(status_error(429, "slow down"), ProviderError::RateLimited);
        assert_eq!(
            status_error(500, r#"{"error":{"type":"api_error","message":"Internal server error"}}"#),
            ProviderError::Http { status: 500, message: "Internal server error".into() }
        );
        // A non-JSON body is never dumped into the message.
        assert_eq!(
            status_error(502, "<html><body>secret upstream detail</body></html>"),
            ProviderError::Http { status: 502, message: "Bad Gateway".into() }
        );
        assert_eq!(status_error(529, ""), ProviderError::Http { status: 529, message: "request failed".into() });
    }

    #[test]
    fn loopback_urls_use_the_direct_client() {
        let direct = client_for("http://localhost:11434/v1").unwrap() as *const reqwest::Client;
        assert_eq!(direct, direct_client().unwrap() as *const _);
        let cloud = client_for("https://api.anthropic.com").unwrap() as *const reqwest::Client;
        assert_eq!(cloud, client().unwrap() as *const _);
        assert_ne!(direct, cloud);
    }
}
