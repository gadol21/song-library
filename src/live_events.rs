//! Lightweight server-sent events (SSE) broadcast for non-disruptive live UI sync.
//!
//! When external callers (such as the local MCP server) mutate songs, hidot, or performances, or launch
//! background AI song preparation jobs/batches, publishing an event here lets open browser/desktop tabs
//! refresh their Library, Performances, and active-batch status automatically without interrupting edits.

use std::convert::Infallible;
use std::sync::OnceLock;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use serde::Serialize;
use tokio::sync::broadcast;

const CHANNEL_CAPACITY: usize = 64;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(25);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    SongsChanged {
        #[serde(skip_serializing_if = "Option::is_none")]
        song_id: Option<String>,
        reason: String,
    },
    PerformancesChanged {
        #[serde(skip_serializing_if = "Option::is_none")]
        performance_id: Option<String>,
        reason: String,
    },
    BatchStarted {
        batch_id: String,
        count: usize,
    },
    JobStarted {
        job_id: String,
        title: String,
        artist: String,
    },
    ColabStatusChanged,
}

fn sender() -> &'static broadcast::Sender<LiveEvent> {
    static TX: OnceLock<broadcast::Sender<LiveEvent>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        tx
    })
}

/// Broadcast a live UI sync event. Safe to call when no UI client is connected.
pub fn publish(event: LiveEvent) {
    let _ = sender().send(event);
}

/// Subscribe to future live UI sync events.
pub fn subscribe() -> broadcast::Receiver<LiveEvent> {
    sender().subscribe()
}

/// Axum handler for `GET /api/events` (Server-Sent Events).
pub async fn sse_handler() -> Response {
    let rx = subscribe();
    let stream = stream::unfold((rx, true), |(mut rx, first)| async move {
        if first {
            let init = ": connected\n\n".to_string();
            return Some((Ok::<String, Infallible>(init), (rx, false)));
        }
        loop {
            match tokio::time::timeout(KEEPALIVE_INTERVAL, rx.recv()).await {
                Ok(Ok(event)) => {
                    if let Ok(json) = serde_json::to_string(&event) {
                        let frame = format!("data: {}\n\n", json);
                        return Some((Ok::<String, Infallible>(frame), (rx, false)));
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    // Client missed some events; ask it to refresh songs & performances once.
                    if let Ok(json) = serde_json::to_string(&LiveEvent::SongsChanged {
                        song_id: None,
                        reason: "lagged".into(),
                    }) {
                        let frame = format!("data: {}\n\n", json);
                        return Some((Ok::<String, Infallible>(frame), (rx, false)));
                    }
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => return None,
                Err(_) => {
                    return Some((
                        Ok::<String, Infallible>(": keepalive\n\n".into()),
                        (rx, false),
                    ));
                }
            }
        }
    });

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::CONNECTION, "keep-alive"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_delivers_event_to_subscribers() {
        let mut rx = subscribe();
        let ev = LiveEvent::BatchStarted {
            batch_id: "b-test-1".into(),
            count: 3,
        };
        publish(ev.clone());
        loop {
            match rx.try_recv() {
                Ok(received) if received == ev => break,
                Ok(_) => continue,
                Err(e) => panic!("expected published event, got {:?}", e),
            }
        }
        let serialized = serde_json::to_value(&ev).unwrap();
        assert_eq!(serialized["type"], "batch_started");
        assert_eq!(serialized["batch_id"], "b-test-1");
        assert_eq!(serialized["count"], 3);
    }
}
