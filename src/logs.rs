//! A small replay buffer and live stream of the service's tracing events.

use std::collections::{BTreeMap, VecDeque};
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
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::Context;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, Layer};

use crate::admin::{Runtime, require_local_admin};
use crate::portal::ApiResult;
use crate::watch;

const BUFFER: usize = 1000;
const REDACTED: &str = "[已隐藏]";

#[derive(Clone, Serialize)]
struct Entry {
    id: String,
    time: i64,
    level: String,
    target: String,
    message: String,
    location: Option<String>,
    fields: BTreeMap<String, String>,
}

struct Replay {
    sequence: u64,
    entries: VecDeque<Arc<Entry>>,
}

struct Logbook {
    generation: i64,
    replay: Mutex<Replay>,
    live: broadcast::Sender<Arc<Entry>>,
}

static LOGS: LazyLock<Logbook> = LazyLock::new(|| Logbook {
    generation: watch::now_ms(),
    replay: Mutex::new(Replay {
        sequence: 0,
        entries: VecDeque::with_capacity(BUFFER),
    }),
    live: broadcast::channel(BUFFER).0,
});

static SECRETS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
            https?://[^\s"']+
            | ["']?\b(?:authorization|uid|cid|seid|kid|[a-z0-9_.-]*(?:token|password|cookie|api[_-]?key|secret))\b["']?
              \s*[:=]\s*(?:(?:bearer|basic)[\x20\t]+)?(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^\s;,"']+)
            | \bBearer[\x20\t]+[a-z0-9._~+/-]+=*
        "#,
    )
    .expect("log redaction regex")
});

fn service_target(target: &str) -> bool {
    target == "yingdu" || target.starts_with("yingdu::")
}

fn redact(value: &str) -> String {
    SECRETS
        .replace_all(value, REDACTED)
        .chars()
        .take(2400)
        .collect()
}

fn sensitive_field(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "authorization" | "uid" | "cid" | "seid" | "kid"
    ) || [
        "authorization",
        "token",
        "password",
        "cookie",
        "apikey",
        "_key",
        "secret",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
}

#[derive(Default)]
struct Details {
    message: String,
    fields: BTreeMap<String, String>,
}

impl Visit for Details {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if sensitive_field(field.name()) {
            self.fields.insert(field.name().into(), REDACTED.into());
        } else {
            self.record_str(field, &format!("{value:?}"));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        let name = field.name();
        if name == "message" {
            self.message = redact(value);
        } else {
            let value = if sensitive_field(name) {
                REDACTED.into()
            } else {
                redact(value)
            };
            self.fields.insert(name.into(), value);
        }
    }
}

/// The console filter controls terminal output. The panel captures all service levels.
pub fn subscriber(console: EnvFilter) -> impl Subscriber + Send + Sync {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(console))
        .with(Capture.with_filter(filter_fn(|meta| service_target(meta.target()))))
}

pub struct Capture;

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &TraceEvent<'_>, _: Context<'_, S>) {
        let meta = event.metadata();
        if !service_target(meta.target()) {
            return;
        }
        let mut details = Details::default();
        event.record(&mut details);
        let Ok(mut replay) = LOGS.replay.lock() else {
            return;
        };
        replay.sequence += 1;
        let entry = Arc::new(Entry {
            id: format!("{}-{}", LOGS.generation, replay.sequence),
            time: watch::now_ms(),
            level: meta.level().to_string(),
            target: meta.target().to_string(),
            message: details.message,
            location: meta
                .file()
                .zip(meta.line())
                .map(|(file, line)| format!("{file}:{line}")),
            fields: details.fields,
        });
        if replay.entries.len() == BUFFER {
            replay.entries.pop_front();
        }
        replay.entries.push_back(entry.clone());
        let _ = LOGS.live.send(entry);
    }
}

pub(crate) async fn stream(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    require_local_admin(&runtime, &headers)?;
    let (replay, receiver) = {
        let replay = LOGS.replay.lock().expect("log buffer");
        (replay.entries.clone(), LOGS.live.subscribe())
    };
    let stream = futures_util::stream::unfold(
        (replay, receiver, runtime, headers),
        |(mut replay, mut receiver, runtime, headers)| async move {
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
            if require_local_admin(&runtime, &headers).is_err() {
                return None;
            }
            let data = serde_json::to_string(&*entry).ok()?;
            Some((
                Ok::<_, Infallible>(Event::default().event("log").id(&entry.id).data(data)),
                (replay, receiver, runtime, headers),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_all_service_levels_and_redacts_details_with_a_quiet_console() {
        tracing::subscriber::with_default(subscriber(EnvFilter::new("warn")), || {
            tracing::info!(target: "yingdu::logs_test", "panel startup event");
            tracing::debug!(target: "yingdu::logs_test", request = "GET /Items", access_token = "fake token value",
                error = r#"error on https://example.invalid/api?key=demo; password="not for display""#,
                "debug event");
            tracing::trace!(target: "yingdu::logs_test", "same trace event");
            tracing::trace!(target: "yingdu::logs_test", "same trace event");
            tracing::info!(target: "yingdu_dependency", "dependency event");
        });

        let replay = LOGS.replay.lock().unwrap();
        let entries = &replay.entries;
        assert!(
            entries
                .iter()
                .any(|entry| entry.message == "panel startup event")
        );
        let debug = entries
            .iter()
            .find(|entry| entry.message == "debug event")
            .unwrap();
        assert_eq!(debug.level, "DEBUG");
        assert_eq!(debug.fields["request"], "GET /Items");
        assert_eq!(debug.fields["access_token"], REDACTED);
        assert_eq!(debug.fields["error"], "error on [已隐藏] [已隐藏]");
        assert!(debug.location.is_some());
        let ids: Vec<_> = entries
            .iter()
            .filter(|entry| entry.message == "same trace event")
            .map(|entry| &entry.id)
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        assert!(
            !entries
                .iter()
                .any(|entry| entry.message == "dependency event")
        );
    }
}
