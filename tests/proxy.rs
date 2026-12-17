//! The proxy end to end: a stand-in Emby upstream, a stand-in 115, and the
//! requests a player actually makes.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use http_body_util::BodyExt;
use pley302::cache::{PlaybackLeases, Redirects, Ttl};
use pley302::config::EmbyServer;
use pley302::mapping::{Mapping, StrmIndex, Target};
use pley302::proxy::{self, Proxy};
use pley302::resolver::Resolver;
use tower::ServiceExt;

const MEDIA: &[u8] = b"media-bytes";

#[derive(Debug)]
struct SeenRequest {
    method: String,
    path: String,
    user_agent: String,
    range: Option<String>,
    if_range: Option<String>,
}

#[derive(Debug)]
struct EdgeState {
    status: AtomicU16,
    seen: Mutex<Vec<SeenRequest>>,
}

impl EdgeState {
    fn set_status(&self, status: u16) {
        self.status.store(status, Ordering::Relaxed);
    }

    fn seen(&self) -> Vec<SeenRequest> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

async fn start_edge() -> (String, Arc<EdgeState>) {
    let state = Arc::new(EdgeState {
        status: AtomicU16::new(200),
        seen: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .fallback(any(edge_response))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), state)
}

async fn edge_response(State(state): State<Arc<EdgeState>>, request: Request<Body>) -> Response {
    let (parts, _) = request.into_parts();
    let header_text = |name: header::HeaderName| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    state.seen.lock().unwrap().push(SeenRequest {
        method: parts.method.to_string(),
        path: parts.uri.path().to_string(),
        user_agent: header_text(header::USER_AGENT).unwrap_or_default(),
        range: header_text(header::RANGE),
        if_range: header_text(header::IF_RANGE),
    });

    let forced = state.status.load(Ordering::Relaxed);
    if forced != 200 {
        return (
            StatusCode::from_u16(forced).unwrap_or(StatusCode::BAD_GATEWAY),
            "rejected",
        )
            .into_response();
    }

    let range = parts
        .headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_test_range);
    let (start, end) = range.unwrap_or((0, MEDIA.len() - 1));
    let selected = if parts.method == axum::http::Method::HEAD {
        Vec::new()
    } else {
        MEDIA[start..=end].to_vec()
    };
    let mut response = Response::new(Body::from(selected));
    *response.status_mut() = if range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("video/x-matroska"),
    );
    headers.insert(
        header::CONTENT_LENGTH,
        header::HeaderValue::from_str(&(end - start + 1).to_string()).unwrap(),
    );
    headers.insert(
        header::ACCEPT_RANGES,
        header::HeaderValue::from_static("bytes"),
    );
    headers.insert(
        header::ETAG,
        header::HeaderValue::from_static("\"edge-etag\""),
    );
    if range.is_some() {
        headers.insert(
            header::CONTENT_RANGE,
            header::HeaderValue::from_str(&format!("bytes {start}-{end}/{}", MEDIA.len())).unwrap(),
        );
    }
    response
}

fn parse_test_range(value: &str) -> Option<(usize, usize)> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    let start = start.parse().ok()?;
    let end = end.parse::<usize>().ok()?.min(MEDIA.len() - 1);
    (start <= end).then_some((start, end))
}

struct Stub115 {
    edge: String,
    asked: Mutex<Vec<String>>,
    fresh: Mutex<Vec<bool>>,
    resolutions: AtomicUsize,
    delay: Duration,
}

#[async_trait]
impl Resolver for Stub115 {
    fn effective_user_agent(&self, requested: &str) -> String {
        requested.to_string()
    }

    async fn resolve(&self, target: &Target, _agent: &str, fresh: bool) -> Result<String, String> {
        self.asked.lock().unwrap().push(target.value.clone());
        self.fresh.lock().unwrap().push(fresh);
        tokio::time::sleep(self.delay).await;
        let number = self.resolutions.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(format!(
            "{}/media/{number}",
            self.edge.trim_end_matches('/')
        ))
    }

    fn clear(&self) {}

    fn clear_index(&self) {}

    fn stats(&self) -> pley302::library::Stats {
        pley302::library::Stats::default()
    }
}

async fn upstream() -> String {
    let app = Router::new().fallback(any(|request: Request<Body>| async move {
        match request.uri().path() {
            "/Items/42/PlaybackInfo" => axum::Json(serde_json::json!({
                "PlaySessionId": "upstream-play-session",
                "MediaSources": [{
                    "Id": "src-1",
                    "Path": "/mnt/cloud/115/媒体库/电影/片.mkv",
                    "Container": "mkv",
                    "Name": "片.mkv"
                }]
            }))
            .into_response(),
            "/Sessions/Playing" | "/Sessions/Playing/Progress" | "/Sessions/Playing/Stopped" => {
                StatusCode::NO_CONTENT.into_response()
            }
            "/System/Info" => axum::Json(serde_json::json!({"ServerName": "stub"})).into_response(),
            "/.well-known/oauth-authorization-server" => {
                let host = request
                    .headers()
                    .get("host")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let proto = request
                    .headers()
                    .get("x-forwarded-proto")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("http");
                axum::Json(serde_json::json!({
                    "issuer": format!("{proto}://{host}")
                }))
                .into_response()
            }
            "/oauth/authorize" => (
                StatusCode::FOUND,
                [("location", "pley://callback?code=abc")],
            )
                .into_response(),
            _ => (StatusCode::NOT_FOUND, "no").into_response(),
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}")
}

fn make_proxy(host: &str, mapping: &str, edge: &str) -> (Arc<Proxy>, Arc<Stub115>) {
    make_proxy_with_delay(host, mapping, edge, Duration::ZERO)
}

fn make_proxy_with_delay(
    host: &str,
    mapping: &str,
    edge: &str,
    delay: Duration,
) -> (Arc<Proxy>, Arc<Stub115>) {
    make_proxy_with_options(host, mapping, edge, delay, false)
}

fn make_proxy_with_options(
    host: &str,
    mapping: &str,
    edge: &str,
    delay: Duration,
    prefetch: bool,
) -> (Arc<Proxy>, Arc<Stub115>) {
    let server = EmbyServer {
        name: "test".into(),
        host: host.to_string(),
        proxy_port: 8096,
        filepath_mapping: mapping.into(),
        ..EmbyServer::default()
    };
    let stub = Arc::new(Stub115 {
        edge: edge.to_string(),
        asked: Mutex::new(Vec::new()),
        fresh: Mutex::new(Vec::new()),
        resolutions: AtomicUsize::new(0),
        delay,
    });
    let proxy = Arc::new(Proxy {
        mapping: Mapping::new(&server),
        index: Mutex::new(StrmIndex::new(&[])),
        redirects: Redirects::new(60, 2, 64),
        leases: PlaybackLeases::new(64),
        playback: Ttl::new(60),
        v115: stub.clone(),
        http: reqwest::Client::new(),
        upstream_http: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        rewrite_cors_js: false,
        prefetch,
        server,
    });
    (proxy, stub)
}

async fn send(
    proxy: Arc<Proxy>,
    request: Request<Body>,
) -> (StatusCode, HashMap<String, String>, Vec<u8>) {
    let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy), request)
        .await
        .unwrap();
    let status = response.status();
    let headers: HashMap<String, String> = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, body.to_vec())
}

async fn call_request(
    proxy: Arc<Proxy>,
    method: &str,
    uri: &str,
    extra_headers: &[(&str, &str)],
    body: Body,
    peer: Option<&str>,
) -> (StatusCode, HashMap<String, String>, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if !extra_headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
    {
        builder = builder.header("user-agent", "SenPlayer/6.3.1");
    }
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }
    let mut request = builder.body(body).unwrap();
    if let Some(peer) = peer {
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    send(proxy, request).await
}

async fn call(
    proxy: Arc<Proxy>,
    method: &str,
    uri: &str,
) -> (StatusCode, HashMap<String, String>, String) {
    let (status, headers, body) = call_request(proxy, method, uri, &[], Body::empty(), None).await;
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

async fn stop(proxy: Arc<Proxy>, token: &str, item: &str, play_session: &str) -> StatusCode {
    let body = serde_json::json!({
        "ItemId": item,
        "PlaySessionId": play_session,
    })
    .to_string();
    call_request(
        proxy,
        "POST",
        "/Sessions/Playing/Stopped",
        &[
            ("content-type", "application/json"),
            ("x-emby-token", token),
        ],
        Body::from(body),
        None,
    )
    .await
    .0
}

#[tokio::test]
async fn play_streams_managed_media_through_the_lease() {
    let host = upstream().await;
    let (edge, state) = start_edge().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let stream = "/videos/42/stream?MediaSourceId=src-1&PlaySessionId=play-1&api_key=user-token";

    let (status, headers, body) = call(proxy, "GET", stream).await;

    assert_eq!(status, StatusCode::OK);
    assert!(!headers.contains_key("location"));
    assert_eq!(body, "media-bytes");
    let seen = state.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/media/1");
    assert_eq!(seen[0].user_agent, "SenPlayer/6.3.1");
    assert_eq!(stub.resolutions.load(Ordering::Relaxed), 1);
    assert_eq!(
        stub.asked.lock().unwrap().as_slice(),
        ["/媒体库/电影/片.mkv".to_string()]
    );
}

#[tokio::test]
async fn seek_ranges_keep_the_same_url_and_forward_range_headers() {
    let host = upstream().await;
    let (edge, state) = start_edge().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let stream = "/videos/42/stream?MediaSourceId=src-1&PlaySessionId=play-1";

    assert_eq!(call(proxy.clone(), "GET", stream).await.0, StatusCode::OK);
    let (status, headers, body) = call_request(
        proxy,
        "GET",
        stream,
        &[("range", "bytes=2-5"), ("if-range", "\"edge-etag\"")],
        Body::empty(),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        headers.get("content-range").map(String::as_str),
        Some("bytes 2-5/11")
    );
    assert_eq!(body, b"dia-");
    let seen = state.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].path, "/media/1");
    assert_eq!(seen[1].range.as_deref(), Some("bytes=2-5"));
    assert_eq!(seen[1].if_range.as_deref(), Some("\"edge-etag\""));
    assert_eq!(stub.resolutions.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_changed_client_network_keeps_the_leased_url() {
    let host = upstream().await;
    let (edge, state) = start_edge().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let uri = "/videos/42/stream?MediaSourceId=src-1&PlaySessionId=play-1&DeviceId=device-1";

    for (forwarded, peer) in [
        ("198.51.100.10", "198.51.100.10:31000"),
        ("203.0.113.20", "203.0.113.20:32000"),
    ] {
        let (status, _, _) = call_request(
            proxy.clone(),
            "GET",
            uri,
            &[("x-real-ip", forwarded)],
            Body::empty(),
            Some(peer),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    let paths: Vec<_> = state.seen().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/media/1", "/media/1"]);
    assert_eq!(stub.resolutions.load(Ordering::Relaxed), 1);
    assert_eq!(*stub.fresh.lock().unwrap(), [false]);
}

#[tokio::test]
async fn progress_changes_and_pausing_do_not_release_the_lease() {
    let host = upstream().await;
    let (edge, state) = start_edge().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let stream = "/videos/42/stream?MediaSourceId=src-1&PlaySessionId=play-1";

    assert_eq!(call(proxy.clone(), "GET", stream).await.0, StatusCode::OK);
    let progress = serde_json::json!({
        "ItemId": "42",
        "PlaySessionId": "play-1",
        "EventName": "Pause",
    })
    .to_string();
    let (status, _, _) = call_request(
        proxy.clone(),
        "POST",
        "/Sessions/Playing/Progress",
        &[
            ("content-type", "application/json"),
            ("x-emby-token", "user-token"),
        ],
        Body::from(progress),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    assert_eq!(call(proxy, "GET", stream).await.0, StatusCode::OK);
    let paths: Vec<_> = state.seen().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/media/1", "/media/1"]);
    assert_eq!(stub.resolutions.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn rejected_pinned_urls_are_returned_without_reissuing_the_link() {
    let host = upstream().await;
    let (edge, state) = start_edge().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let stream = "/videos/42/stream?MediaSourceId=src-1&PlaySessionId=play-1";

    assert_eq!(call(proxy.clone(), "GET", stream).await.0, StatusCode::OK);
    for rejected in [StatusCode::FORBIDDEN, StatusCode::NOT_FOUND] {
        state.set_status(rejected.as_u16());
        let (status, _, body) =
            call_request(proxy.clone(), "GET", stream, &[], Body::empty(), None).await;
        assert_eq!(status, rejected);
        assert_eq!(body, b"rejected");
    }

    let paths: Vec<_> = state.seen().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/media/1", "/media/1", "/media/1"]);
    assert_eq!(stub.resolutions.load(Ordering::Relaxed), 1);
    assert_eq!(stub.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn stopped_releases_only_the_matching_play_session() {
    let host = upstream().await;
    let (edge, state) = start_edge().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let first = "/videos/42/stream?MediaSourceId=src-1&PlaySessionId=play-1&api_key=user-token";
    let second = "/videos/42/stream?MediaSourceId=src-1&PlaySessionId=play-2&api_key=user-token";

    assert_eq!(call(proxy.clone(), "GET", first).await.0, StatusCode::OK);
    assert_eq!(call(proxy.clone(), "GET", second).await.0, StatusCode::OK);
    assert_eq!(
        stop(proxy.clone(), "user-token", "42", "play-1").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(call(proxy.clone(), "GET", second).await.0, StatusCode::OK);
    assert_eq!(call(proxy.clone(), "GET", first).await.0, StatusCode::OK);

    let paths: Vec<_> = state.seen().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/media/1", "/media/2", "/media/2", "/media/3"]);
    assert_eq!(stub.resolutions.load(Ordering::Relaxed), 3);
    assert_eq!(stub.asked.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn concurrent_first_requests_share_one_resolution() {
    let host = upstream().await;
    let (edge, state) = start_edge().await;
    let (proxy, stub) = make_proxy_with_delay(
        &host,
        "/mnt/cloud/115 => /",
        &edge,
        Duration::from_millis(30),
    );
    let stream = "/videos/42/stream?MediaSourceId=src-1&PlaySessionId=play-1&api_key=user-token";
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let proxy = proxy.clone();
        tasks.push(tokio::spawn(
            async move { call(proxy, "GET", stream).await.0 },
        ));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap(), StatusCode::OK);
    }

    let paths: Vec<_> = state.seen().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/media/1"; 8]);
    assert_eq!(stub.resolutions.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn prefetch_populates_the_same_lease_used_by_playback() {
    let host = upstream().await;
    let (edge, state) = start_edge().await;
    let (proxy, stub) = make_proxy_with_options(
        &host,
        "/mnt/cloud/115 => /",
        &edge,
        Duration::from_millis(30),
        true,
    );

    let (status, _, _) = call(
        proxy.clone(),
        "POST",
        "/Items/42/PlaybackInfo?api_key=user-token",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stream = "/videos/42/stream?MediaSourceId=src-1&DeviceId=device-1\
                  &PlaySessionId=upstream-play-session&api_key=user-token";
    assert_eq!(call(proxy, "GET", stream).await.0, StatusCode::OK);

    let paths: Vec<_> = state.seen().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/media/1"]);
    assert_eq!(stub.resolutions.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn head_is_relayed_through_the_lease() {
    let host = upstream().await;
    let (edge, state) = start_edge().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let (status, headers, body) = call_request(
        proxy,
        "HEAD",
        "/videos/42/stream?MediaSourceId=src-1",
        &[],
        Body::empty(),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-length").map(String::as_str),
        Some("11")
    );
    assert!(body.is_empty());
    let seen = state.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "HEAD");
    assert_eq!(stub.resolutions.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn playback_info_is_pointed_back_at_us_with_the_play_session() {
    let host = upstream().await;
    let (edge, _) = start_edge().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let (status, _, body) = call(proxy, "POST", "/Items/42/PlaybackInfo?api_key=test-token").await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    let source = &value["MediaSources"][0];
    let path = source["Path"].as_str().unwrap();
    assert!(
        path.starts_with("http://127.0.0.1:8096/videos/42/stream?"),
        "{path}"
    );
    assert!(path.contains("MediaSourceId=src-1"));
    assert!(path.contains("PlaySessionId=upstream-play-session"));
    assert_eq!(source["Protocol"], "Http");
    assert_eq!(source["IsRemote"], true);
}

#[tokio::test]
async fn playback_info_cache_is_isolated_by_account() {
    let host = upstream().await;
    let (edge, _) = start_edge().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let uri = "/Items/42/PlaybackInfo?DeviceId=device-1";

    for token in ["token-a", "token-b"] {
        let (status, _, body) = call_request(
            proxy.clone(),
            "POST",
            uri,
            &[("x-emby-token", token)],
            Body::empty(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let path = value["MediaSources"][0]["Path"].as_str().unwrap();
        assert!(path.contains(&format!("api_key={token}")), "{path}");
        assert!(!path.contains("token-a&") || token == "token-a", "{path}");
    }
}

#[tokio::test]
async fn other_requests_are_passed_through() {
    let host = upstream().await;
    let (edge, _) = start_edge().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let (status, _, body) = call(proxy, "GET", "/System/Info").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("stub"));
}

#[tokio::test]
async fn an_http_mapping_still_redirects_without_asking_115() {
    let host = upstream().await;
    let (edge, _) = start_edge().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/alist => https://ol.example.com/d/115", &edge);
    let (status, headers, _) = call(proxy, "GET", "/d/mnt/alist/电影/片.mkv").await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get("location").map(String::as_str),
        Some("https://ol.example.com/d/115/%E7%94%B5%E5%BD%B1/%E7%89%87.mkv")
    );
    assert!(stub.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_upstream_is_reported_as_it_answered() {
    let host = upstream().await;
    let (edge, _) = start_edge().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let (status, _, body) = call(proxy, "GET", "/videos/999/stream?MediaSourceId=src-1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("404"), "{body}");
}

#[tokio::test]
async fn host_and_x_forwarded_proto_are_forwarded_upstream() {
    let host = upstream().await;
    let (edge, _) = start_edge().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let (status, _, body) = call_request(
        proxy,
        "GET",
        "/.well-known/oauth-authorization-server",
        &[
            ("host", "media.example.com"),
            ("x-forwarded-proto", "https"),
        ],
        Body::empty(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["issuer"], "https://media.example.com");
}

#[tokio::test]
async fn upstream_redirects_in_passthrough_are_not_followed() {
    let host = upstream().await;
    let (edge, _) = start_edge().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", &edge);
    let (status, headers, _) = call(proxy, "GET", "/oauth/authorize").await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get("location").map(String::as_str),
        Some("pley://callback?code=abc")
    );
}
