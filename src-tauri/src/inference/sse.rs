//! Turns a Server-Sent Events byte stream into a `DeltaStream`, with cancellation.
//!
//! `eventsource-stream` does the wire parsing (comments, `\r\n`, events split across chunks);
//! each provider supplies an [`SseParser`] that maps its events to deltas. The driver is
//! generic over the byte stream so parsers are unit-tested against fixture bytes cut at
//! arbitrary chunk boundaries, with no HTTP involved.

use std::collections::VecDeque;
use std::pin::Pin;
use std::time::Duration;

use eventsource_stream::{EventStream, EventStreamError, Eventsource};
use futures::{Stream, StreamExt};
use tokio_util::sync::CancellationToken;

use super::{DeltaStream, ProviderError, StreamDelta};

pub(crate) type Item = Result<StreamDelta, ProviderError>;

/// After the provider's terminal event, wait this long for the server to close the body so
/// the connection goes back to the pool for the next capture instead of being torn down.
const DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// Provider-specific half of the stream: one call per SSE event.
pub(crate) trait SseParser: Send + 'static {
    /// Handle one event (`event` is `"message"` when the server sent no `event:` line).
    /// Push any deltas or an error to `out`; return `true` once the answer is complete.
    fn on_event(&mut self, event: &str, data: &str, out: &mut Vec<Item>) -> bool;

    /// The byte stream ended. Push anything still owed (for example the final `Usage`).
    fn on_end(&mut self, out: &mut Vec<Item>);
}

struct State<S, P> {
    /// `None` once the stream is over; dropping it is what closes the HTTP connection.
    events: Option<Pin<Box<EventStream<S>>>>,
    parser: P,
    cancel: CancellationToken,
    pending: VecDeque<Item>,
    /// The parser saw its terminal event; only waiting for the body to close.
    draining: bool,
    /// Dropped with the stream (for example the Gemini uploaded-file cleanup).
    _guard: Option<Box<dyn Send>>,
}

impl<S, P: SseParser> State<S, P> {
    fn finish(&mut self) {
        if !self.draining {
            let mut out = Vec::new();
            self.parser.on_end(&mut out);
            self.pending.extend(out);
        }
        self.events = None;
    }

    fn fail(&mut self, error: ProviderError) {
        self.pending.push_back(Err(error));
        self.events = None;
    }
}

/// Drive `bytes` through `parser`. The returned stream ends after the first error, yields
/// `Err(Cancelled)` and ends as soon as `cancel` fires, and in both cases drops `bytes`
/// immediately so the request is aborted rather than left running.
pub(crate) fn delta_stream<S, B, E, P>(bytes: S, parser: P, cancel: CancellationToken, guard: Option<Box<dyn Send>>) -> DeltaStream
where
    S: Stream<Item = Result<B, E>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
    P: SseParser,
{
    let state = State {
        events: Some(Box::pin(bytes.eventsource())),
        parser,
        cancel,
        pending: VecDeque::new(),
        draining: false,
        _guard: guard,
    };
    Box::pin(futures::stream::unfold(state, |mut state| async move {
        loop {
            if let Some(item) = state.pending.pop_front() {
                if item.is_err() {
                    // Nothing after an error is meaningful, and the connection must go.
                    state.pending.clear();
                    state.events = None;
                }
                return Some((item, state));
            }
            let draining = state.draining;
            let events = state.events.as_mut()?;
            let next = tokio::select! {
                biased;
                _ = state.cancel.cancelled() => {
                    state.fail(ProviderError::Cancelled);
                    continue;
                }
                next = async {
                    if draining {
                        tokio::time::timeout(DRAIN_TIMEOUT, events.next()).await.unwrap_or(None)
                    } else {
                        events.next().await
                    }
                } => next,
            };
            match next {
                Some(Ok(_)) if state.draining => {}
                Some(Ok(event)) => {
                    let mut out = Vec::new();
                    state.draining = state.parser.on_event(&event.event, &event.data, &mut out);
                    state.pending.extend(out);
                }
                Some(Err(_)) if state.draining => state.events = None,
                Some(Err(EventStreamError::Transport(error))) => state.fail(ProviderError::Network(error.to_string())),
                Some(Err(_)) => state.fail(ProviderError::Other("the provider sent a malformed event stream".into())),
                None => state.finish(),
            }
        }
    }))
}

/// A `DeltaStream` over an HTTP response body.
pub(crate) fn response_stream<P: SseParser>(
    response: reqwest::Response,
    parser: P,
    cancel: CancellationToken,
    guard: Option<Box<dyn Send>>,
) -> DeltaStream {
    let bytes = response.bytes_stream().map(|chunk| {
        chunk.map_err(|error| match super::http::network_error(error) {
            ProviderError::Network(message) => message,
            other => other.to_string(),
        })
    });
    delta_stream(bytes, parser, cancel, guard)
}

#[cfg(test)]
pub(crate) mod testing {
    //! Fixture helpers shared by the provider unit tests.
    use super::*;

    /// Run `parser` over `fixture` delivered in `chunk`-byte pieces and collect every item.
    pub(crate) async fn run<P: SseParser>(parser: P, fixture: &str, chunk: usize) -> Vec<Item> {
        let pieces: Vec<Result<Vec<u8>, std::convert::Infallible>> =
            fixture.as_bytes().chunks(chunk.max(1)).map(|piece| Ok(piece.to_vec())).collect();
        delta_stream(futures::stream::iter(pieces), parser, CancellationToken::new(), None).collect().await
    }

    /// The items must be identical however the bytes are cut (1 byte at a time splits every
    /// event, every `\r\n` and every multi-byte character).
    pub(crate) async fn run_all_splits<P: SseParser + Clone>(parser: P, fixture: &str) -> Vec<Item> {
        let whole = run(parser.clone(), fixture, fixture.len()).await;
        for chunk in [1, 2, 3, 7, 16, 61] {
            assert_eq!(run(parser.clone(), fixture, chunk).await, whole, "chunk size {chunk}");
        }
        whole
    }

    pub(crate) fn text(items: &[Item]) -> String {
        items
            .iter()
            .filter_map(|item| match item {
                Ok(StreamDelta::Text(t)) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct Echo {
        ended: bool,
    }

    impl SseParser for Echo {
        fn on_event(&mut self, event: &str, data: &str, out: &mut Vec<Item>) -> bool {
            match data {
                "[DONE]" => return true,
                "boom" => out.push(Err(ProviderError::Other("boom".into()))),
                _ => out.push(Ok(StreamDelta::Text(format!("{event}:{data}")))),
            }
            false
        }
        fn on_end(&mut self, out: &mut Vec<Item>) {
            self.ended = true;
            out.push(Ok(StreamDelta::Usage { input_tokens: 1, output_tokens: 2, cached_input_tokens: 0 }));
        }
    }

    #[tokio::test]
    async fn tolerates_comments_crlf_and_split_chunks() {
        let fixture = ": keep-alive\r\n\r\nevent: a\r\ndata: one\r\n\r\n:another comment\n\ndata: two\n\ndata: h\u{e9}llo \u{1F600}\n\n";
        let items = testing::run_all_splits(Echo::default(), fixture).await;
        assert_eq!(
            items,
            vec![
                Ok(StreamDelta::Text("a:one".into())),
                Ok(StreamDelta::Text("message:two".into())),
                Ok(StreamDelta::Text("message:h\u{e9}llo \u{1F600}".into())),
                Ok(StreamDelta::Usage { input_tokens: 1, output_tokens: 2, cached_input_tokens: 0 }),
            ]
        );
    }

    #[tokio::test]
    async fn stops_at_the_first_error_and_at_the_terminal_event() {
        let items = testing::run(Echo::default(), "data: one\n\ndata: boom\n\ndata: never\n\n", 5).await;
        assert_eq!(items, vec![Ok(StreamDelta::Text("message:one".into())), Err(ProviderError::Other("boom".into()))]);
        // After the terminal event later events are ignored and `on_end` is not consulted.
        let items = testing::run(Echo::default(), "data: one\n\ndata: [DONE]\n\ndata: late\n\n", 4).await;
        assert_eq!(items, vec![Ok(StreamDelta::Text("message:one".into()))]);
    }

    #[tokio::test]
    async fn cancel_ends_a_stalled_stream_promptly() {
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, String>>(4);
        tx.send(Ok(b"data: one\n\n".to_vec())).await.unwrap();
        let cancel = CancellationToken::new();
        let bytes = tokio_stream::wrappers::ReceiverStream::new(rx);
        let mut stream = delta_stream(bytes, Echo::default(), cancel.clone(), None);
        assert_eq!(stream.next().await, Some(Ok(StreamDelta::Text("message:one".into()))));
        // The sender stays open and silent: only the token can end the stream.
        let started = std::time::Instant::now();
        let canceller = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            canceller.cancel();
        });
        assert_eq!(stream.next().await, Some(Err(ProviderError::Cancelled)));
        assert_eq!(stream.next().await, None);
        assert!(started.elapsed() < Duration::from_millis(130), "took {:?}", started.elapsed());
        // The byte source was dropped, which is what aborts the HTTP request.
        assert!(tx.is_closed());
    }

    #[tokio::test]
    async fn transport_errors_become_network_errors() {
        let pieces: Vec<Result<Vec<u8>, String>> = vec![Ok(b"data: one\n\n".to_vec()), Err("connection reset".into())];
        let items: Vec<Item> =
            delta_stream(futures::stream::iter(pieces), Echo::default(), CancellationToken::new(), None).collect().await;
        assert_eq!(
            items,
            vec![Ok(StreamDelta::Text("message:one".into())), Err(ProviderError::Network("connection reset".into()))]
        );
    }
}
