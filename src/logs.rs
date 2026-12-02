//! A small replay buffer and live stream of the service's tracing events.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::fmt::Debug;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use serde::Serialize;
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Event as TraceEvent, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

use crate::admin::{Runtime, require_admin};
use crate::portal::ApiResult;

const BUFFER: usize = 200;

#[derive(Clone, Serialize)]
struct Entry {
    time: i64,
    level: String,
    target: String,
    message: String,
}

struct Logbook {
    replay: Mutex<VecDeque<Arc<Entry>>>,
    live: broadcast::Sender<Arc<Entry>>,
}

static LOGS: LazyLock<Logbook> = LazyLock::new(|| Logbook {
    replay: Mutex::new(VecDeque::with_capacity(BUFFER)),
    live: broadcast::channel(BUFFER).0,
});

static SECRETS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)https?://[^\s"']+|\b(?:authorization|api_key|cookie|token|password|uid|cid|seid|kid)\s*[:=]\s*(?:bearer\s+)?["']?[^\s;"']+"#
).expect("log redaction regex")
});

#[derive(Default)]
struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0 = value.to_string();
        }
    }
}

pub struct Capture;

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &TraceEvent<'_>, _: Context<'_, S>) {
        let meta = event.metadata();
        if !meta.target().starts_with("pley302") {
            return;
        }
        let mut message = Message::default();
        event.record(&mut message);
        if message.0.is_empty() {
            return;
        }
        let entry = Arc::new(Entry {
            time: crate::watch::now_ms(),
            level: meta.level().to_string(),
            target: meta.target().to_string(),
            message: SECRETS
                .replace_all(&message.0, "[已隐藏]")
                .chars()
                .take(600)
                .collect(),
        });
        if let Ok(mut replay) = LOGS.replay.lock() {
            if replay.len() == BUFFER {
                replay.pop_front();
            }
            replay.push_back(entry.clone());
            let _ = LOGS.live.send(entry);
        }
    }
}

pub(crate) async fn stream(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    require_admin(&runtime, &headers)?;
    let (replay, receiver) = {
        let replay = LOGS.replay.lock().expect("log buffer");
        (replay.clone(), LOGS.live.subscribe())
    };
    let token = runtime.config().server.admin_token;
    let stream = futures_util::stream::unfold(
        (replay, receiver, runtime, token),
        |(mut replay, mut receiver, runtime, token)| async move {
            let entry = match replay.pop_front() {
                Some(entry) => entry,
                None => loop {
                    match receiver.recv().await {
                        Ok(entry) => break entry,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                },
            };
            if runtime.config().server.admin_token != token {
                return None;
            }
            let data = serde_json::to_string(&*entry).ok()?;
            Some((
                Ok::<_, Infallible>(Event::default().event("log").data(data)),
                (replay, receiver, runtime, token),
            ))
        },
    );
    let mut response = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(12))
                .text("keep-alive"),
        )
        .into_response();
    response
        .headers_mut()
        .insert("X-Accel-Buffering", HeaderValue::from_static("no"));
    response
        .headers_mut()
        .insert("Cache-Control", HeaderValue::from_static("no-store"));
    Ok(response)
}
