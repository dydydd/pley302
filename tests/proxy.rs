//! The proxy end to end: a stand-in Emby upstream, a stand-in 115, and the
//! requests a player actually makes.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::any;
use http_body_util::BodyExt;
use tower::ServiceExt;
use yingdu::cache::{PlaybackLeases, Redirects, Ttl};
use yingdu::config::{MediaServer, MediaServerKind, PlaybackLine};
use yingdu::mapping::{Mapping, StrmIndex, Target};
use yingdu::proxy::{self, Proxy};
use yingdu::resolver::{Resolver, Viewer};

struct Stub115 {
    url: String,
    bound: Mutex<HashSet<String>>,
    asked: Mutex<Vec<String>>,
    fresh: Mutex<Vec<bool>>,
}

#[async_trait]
impl Resolver for Stub115 {
    async fn resolve_for_user(
        &self,
        target: &Target,
        _agent: &str,
        fresh: bool,
        viewer: Viewer<'_>,
    ) -> Result<Option<String>, String> {
        let user_id = viewer.id;
        if !self.bound.lock().unwrap().contains(user_id) {
            return Ok(None);
        }
        self.asked
            .lock()
            .unwrap()
            .push(format!("{user_id}:{}", target.value));
        self.fresh.lock().unwrap().push(fresh);
        Ok(Some(format!("{}/{}", self.url, user_id)))
    }

    fn clear(&self) {}

    fn clear_index(&self) {}

    fn stats(&self) -> yingdu::library::Stats {
        yingdu::library::Stats::default()
    }
}

async fn upstream() -> String {
    let app = Router::new().fallback(any(|request: Request<Body>| async move {
        match request.uri().path() {
            "/Items/42/PlaybackInfo" => axum::Json(serde_json::json!({
                "PlaySessionId": "upstream-session",
                "MediaSources": [{
                    "Id": "src-1",
                    "Path": "/mnt/cloud/115/媒体库/电影/片.mkv",
                    "Container": "mkv",
                    "Name": "片.mkv"
                }]
            }))
            .into_response(),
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
    serve(app).await
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}")
}

#[derive(Clone, Debug)]
struct MediaRequest {
    method: String,
    range: Option<String>,
    user_agent: String,
}

async fn media_server() -> (String, Arc<Mutex<Vec<MediaRequest>>>) {
    use std::sync::atomic::AtomicU16;

    let status = Arc::new(AtomicU16::new(StatusCode::OK.as_u16()));
    let (url, _, requests) = media_server_with_status(status).await;
    (url, requests)
}

async fn media_server_with_status(
    status: Arc<std::sync::atomic::AtomicU16>,
) -> (
    String,
    Arc<std::sync::atomic::AtomicU16>,
    Arc<Mutex<Vec<MediaRequest>>>,
) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let response_status = status.clone();
    let app = Router::new().fallback(any(move |request: Request<Body>| {
        let seen = seen.clone();
        let response_status = response_status.clone();
        async move {
            seen.lock().unwrap().push(MediaRequest {
                method: request.method().as_str().to_owned(),
                range: request
                    .headers()
                    .get("range")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned),
                user_agent: request
                    .headers()
                    .get("user-agent")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned(),
            });
            let configured = response_status.load(std::sync::atomic::Ordering::Acquire);
            if configured != StatusCode::OK.as_u16() {
                return StatusCode::from_u16(configured).unwrap().into_response();
            }
            let content = b"0123456789abcdef";
            let requested = request
                .headers()
                .get("range")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("bytes="))
                .and_then(|value| value.split_once('-'));
            let (status, start, end) = match requested {
                Some((start, end)) if !start.is_empty() => {
                    let start = start.parse::<usize>().unwrap();
                    let end = end
                        .parse::<usize>()
                        .unwrap_or(content.len() - 1)
                        .min(content.len() - 1);
                    (StatusCode::PARTIAL_CONTENT, start, end)
                }
                _ => (StatusCode::OK, 0, content.len() - 1),
            };
            let body = if request.method() == axum::http::Method::HEAD {
                Body::empty()
            } else {
                Body::from(content[start..=end].to_vec())
            };
            let mut response = axum::response::Response::new(body);
            *response.status_mut() = status;
            let headers = response.headers_mut();
            headers.insert(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("video/mp4"),
            );
            headers.insert(
                axum::http::header::ACCEPT_RANGES,
                axum::http::HeaderValue::from_static("bytes"),
            );
            headers.insert(
                axum::http::header::CONTENT_LENGTH,
                axum::http::HeaderValue::from_str(&(end - start + 1).to_string()).unwrap(),
            );
            if status == StatusCode::PARTIAL_CONTENT {
                headers.insert(
                    axum::http::header::CONTENT_RANGE,
                    axum::http::HeaderValue::from_str(&format!(
                        "bytes {start}-{end}/{}",
                        content.len()
                    ))
                    .unwrap(),
                );
            }
            response
        }
    }));
    (serve(app).await, status, requests)
}

#[tokio::test]
async fn uses_the_authenticated_users_115_account_and_isolates_cached_redirects() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let allow_alice = Arc::new(AtomicBool::new(true));
    let app = Router::new().fallback(any({
        let allow_alice = allow_alice.clone();
        move |request: Request<Body>| {
            let allow_alice = allow_alice.clone();
            async move {
                let user = match request
                    .headers()
                    .get("x-emby-token")
                    .and_then(|value| value.to_str().ok())
                {
                    Some("alice-session") => "alice",
                    Some("bob-session") => "bob",
                    Some("carol-session") => "carol",
                    _ => return StatusCode::UNAUTHORIZED.into_response(),
                };
                match request.uri().path() {
                    "/Users/Me" => axum::Json(serde_json::json!({
                        "Id": format!("uid-{user}"), "Name": user.to_ascii_uppercase()
                    }))
                    .into_response(),
                    "/Items/42/PlaybackInfo" => {
                        let expected = format!("UserId=uid-{user}");
                        assert!(
                            request
                                .uri()
                                .query()
                                .unwrap()
                                .split('&')
                                .any(|p| p == expected)
                        );
                        assert!(!request.headers().contains_key("authorization"));
                        if user == "alice" && !allow_alice.load(Ordering::Relaxed) {
                            return StatusCode::FORBIDDEN.into_response();
                        }
                        axum::Json(serde_json::json!({"MediaSources": [{
                            "Id": "src-1",
                            "Path": "/mnt/cloud/115/film.mkv",
                        }]}))
                        .into_response()
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }
    }));
    let host = serve(app).await;
    let (media, media_requests) = media_server().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &media);

    let (status, _, body) = call(
        proxy.clone(),
        "GET",
        "/emby/Videos/42/stream?DeviceId=shared&UserId=uid-bob&Username=bob&api_key=alice-session",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "0123456789abcdef");
    let (status, _, _) = call(
        proxy.clone(),
        "GET",
        "/Videos/42/stream?DeviceId=shared&UserId=alice&api_key=bob-session",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = call(
        proxy.clone(),
        "GET",
        "/Videos/42/stream?DeviceId=shared&api_key=alice-session",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        *stub.asked.lock().unwrap(),
        ["uid-alice:/film.mkv", "uid-bob:/film.mkv"]
    );
    assert_eq!(
        media_requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.user_agent.as_str())
            .collect::<Vec<_>>(),
        ["SenPlayer/6.3.1"; 3]
    );

    allow_alice.store(false, Ordering::Relaxed);
    let (status, _, _) = call(
        proxy.clone(),
        "GET",
        "/Videos/42/stream?DeviceId=shared&api_key=alice-session",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stub.asked.lock().unwrap().len(), 2);

    let stop = Request::post("/Sessions/Playing/Stopped?DeviceId=shared&api_key=alice-session")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({"ItemId": "42", "PlaySessionId": ""}).to_string(),
        ))
        .unwrap();
    send(proxy.clone(), stop).await;
    let (status, _, _) = call(
        proxy.clone(),
        "GET",
        "/Videos/42/stream?DeviceId=shared&api_key=alice-session",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = call(
        proxy.clone(),
        "GET",
        "/Videos/42/stream?api_key=carol-session",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = call(proxy.clone(), "GET", "/Videos/42/stream?UserId=bob").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    for path in ["d", "r"] {
        let (status, _, _) = call(
            proxy.clone(),
            "GET",
            &format!("/{path}/mnt/cloud/115/film.mkv?api_key=bob-session"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    let stop = Request::post("/Sessions/Playing/Stopped?DeviceId=shared&api_key=bob-session")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({"ItemId": "42", "PlaySessionId": ""}).to_string(),
        ))
        .unwrap();
    let (_, _, _) = send(proxy.clone(), stop).await;
    stub.bound.lock().unwrap().remove("uid-bob");
    let (status, _, message) = call(
        proxy,
        "GET",
        "/Videos/42/stream?DeviceId=shared&api_key=bob-session",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(message.contains("绑定自己的网盘播放账号"));
}

#[tokio::test]
async fn reconnect_reuses_the_authorized_redirect_without_reasking_playback_info() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let playback_info_calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().fallback(any({
        let playback_info_calls = playback_info_calls.clone();
        move |request: Request<Body>| {
            let playback_info_calls = playback_info_calls.clone();
            async move {
                match request.uri().path() {
                    "/Users/Me" => axum::Json(serde_json::json!({
                        "Id": "uid-alice",
                        "Name": "alice",
                    }))
                    .into_response(),
                    "/Items/42/PlaybackInfo" => {
                        let call = playback_info_calls.fetch_add(1, Ordering::Relaxed);
                        if call == 0 {
                            axum::Json(serde_json::json!({
                                "MediaSources": [{
                                    "Id": "src-1",
                                    "Path": "/mnt/cloud/115/film.mkv",
                                }]
                            }))
                            .into_response()
                        } else {
                            StatusCode::NOT_FOUND.into_response()
                        }
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }
    }));
    let host = serve(app).await;
    let (media, _) = media_server().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &media);
    let stream = "/Videos/42/stream?MediaSourceId=src-1&DeviceId=device-1&api_key=alice-session";

    let (status, _, body) = call(proxy.clone(), "GET", stream).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "0123456789abcdef");

    let (status, _, body) = call(proxy.clone(), "GET", stream).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "0123456789abcdef");
    let (status, headers, body) = call(proxy, "HEAD", stream).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-length"], "16");
    assert!(body.is_empty());
    assert_eq!(playback_info_calls.load(Ordering::Relaxed), 1);
    assert_eq!(*stub.asked.lock().unwrap(), ["uid-alice:/film.mkv"]);
}

#[tokio::test]
async fn a_changed_client_network_reuses_the_pinned_link_for_seek_ranges() {
    use std::net::SocketAddr;

    let host = serve(
        Router::new().fallback(any(|request: Request<Body>| async move {
            match request.uri().path() {
                "/Users/Me" => axum::Json(serde_json::json!({
                    "Id": "uid-alice",
                    "Name": "alice",
                }))
                .into_response(),
                "/Items/42/PlaybackInfo" => axum::Json(serde_json::json!({
                    "MediaSources": [{
                        "Id": "src-1",
                        "Path": "/mnt/cloud/115/film.mkv",
                    }]
                }))
                .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        })),
    )
    .await;
    let (media, media_requests) = media_server().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &media);
    let stream = "/Videos/42/stream?MediaSourceId=src-1&DeviceId=device-1&api_key=alice-session";

    let first = Request::get(stream)
        .header("user-agent", "SenPlayer/6.3.1")
        .extension(ConnectInfo(
            "198.51.100.10:31000".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), first)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let first = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(first.as_ref(), b"0123456789abcdef");

    let resumed = "/Videos/42/stream?MediaSourceId=src-1&DeviceId=device-2&api_key=alice-session";
    let second = Request::get(resumed)
        .header("user-agent", "SenPlayer/6.3.1")
        .header("range", "bytes=2-5")
        .extension(ConnectInfo(
            "203.0.113.20:32000".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy), second)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 2-5/16");
    let second = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(second.as_ref(), b"2345");
    let media_requests = media_requests.lock().unwrap();
    assert_eq!(media_requests.len(), 2);
    assert!(media_requests.iter().all(|request| request.method == "GET"));
    assert_eq!(media_requests[0].range, None);
    assert_eq!(media_requests[1].range.as_deref(), Some("bytes=2-5"));
    assert_eq!(*stub.fresh.lock().unwrap(), [false]);
    assert_eq!(stub.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_rejected_pinned_link_stays_pinned_until_that_play_session_stops() {
    use std::sync::atomic::{AtomicU16, Ordering};

    let host = serve(
        Router::new().fallback(any(|request: Request<Body>| async move {
            match request.uri().path() {
                "/Users/Me" => axum::Json(serde_json::json!({
                    "Id": "uid-alice",
                    "Name": "alice",
                }))
                .into_response(),
                "/Items/42/PlaybackInfo" => axum::Json(serde_json::json!({
                    "MediaSources": [{
                        "Id": "src-1",
                        "Path": "/mnt/cloud/115/film.mkv",
                    }]
                }))
                .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        })),
    )
    .await;
    let status = Arc::new(AtomicU16::new(StatusCode::OK.as_u16()));
    let (media, _, requests) = media_server_with_status(status.clone()).await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", &media);
    let first = "/Videos/42/stream?MediaSourceId=src-1&DeviceId=device-1&PlaySessionId=play-1&api_key=alice-session";
    let second = "/Videos/42/stream?MediaSourceId=src-1&DeviceId=device-1&PlaySessionId=play-2&api_key=alice-session";

    assert_eq!(call(proxy.clone(), "GET", first).await.0, StatusCode::OK);
    let pause = Request::post("/Sessions/Playing/Progress?DeviceId=device-1&api_key=alice-session")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "ItemId": "42",
                "PlaySessionId": "play-1",
                "IsPaused": true,
            })
            .to_string(),
        ))
        .unwrap();
    send(proxy.clone(), pause).await;
    assert_eq!(call(proxy.clone(), "GET", first).await.0, StatusCode::OK);
    assert_eq!(stub.asked.lock().unwrap().len(), 1);

    status.store(StatusCode::FORBIDDEN.as_u16(), Ordering::Release);
    assert_eq!(
        call(proxy.clone(), "GET", first).await.0,
        StatusCode::FORBIDDEN
    );
    status.store(StatusCode::NOT_FOUND.as_u16(), Ordering::Release);
    assert_eq!(
        call(proxy.clone(), "GET", first).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(stub.asked.lock().unwrap().len(), 1);
    assert_eq!(*stub.fresh.lock().unwrap(), [false]);

    status.store(StatusCode::OK.as_u16(), Ordering::Release);
    assert_eq!(call(proxy.clone(), "GET", second).await.0, StatusCode::OK);
    assert_eq!(stub.asked.lock().unwrap().len(), 2);

    let stop = Request::post("/Sessions/Playing/Stopped?DeviceId=device-1&api_key=alice-session")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({"ItemId": "42", "PlaySessionId": "play-1"}).to_string(),
        ))
        .unwrap();
    send(proxy.clone(), stop).await;

    assert_eq!(call(proxy.clone(), "GET", second).await.0, StatusCode::OK);
    assert_eq!(stub.asked.lock().unwrap().len(), 2);
    assert_eq!(call(proxy.clone(), "GET", first).await.0, StatusCode::OK);
    assert_eq!(stub.asked.lock().unwrap().len(), 3);
    assert_eq!(*stub.fresh.lock().unwrap(), [false, false, false]);
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.user_agent == "SenPlayer/6.3.1")
    );
}

#[tokio::test]
async fn emby_revalidates_the_user_from_a_successful_proxy_login() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let revoked = Arc::new(AtomicBool::new(false));
    let host = serve(Router::new().fallback(any({
        let revoked = revoked.clone();
        move |request: Request<Body>| {
            let revoked = revoked.clone();
            async move {
                match request.uri().path() {
                    "/emby/Users/AuthenticateByName" => axum::Json(serde_json::json!({
                        "User": {"Id": "uid-alice", "Name": "Alice"},
                        "AccessToken": "emby-alice-token",
                    }))
                    .into_response(),
                    "/Users/Me" => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Unrecognized Guid format.",
                    )
                        .into_response(),
                    "/Users/uid-alice" => {
                        assert_eq!(request.headers()["x-emby-token"], "emby-alice-token");
                        if revoked.load(Ordering::Relaxed) {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        axum::Json(serde_json::json!({"Id": "uid-alice", "Name": "Alice"}))
                            .into_response()
                    }
                    "/Items/42/PlaybackInfo" => {
                        if request.headers().contains_key("x-emby-token") {
                            assert_eq!(request.headers()["x-emby-token"], "emby-alice-token");
                            assert_eq!(request.uri().query(), Some("UserId=uid-alice"));
                        }
                        if revoked.load(Ordering::Relaxed) {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        axum::Json(serde_json::json!({"MediaSources": [{
                            "Id": "src-1",
                            "Path": "/CloudNAS/CloudDrive/115open/emby/film.mkv",
                        }]}))
                        .into_response()
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }
    })))
    .await;
    let (media, _) = media_server().await;
    let (mut proxy, stub) = make_proxy(&host, "/CloudNAS/CloudDrive/115open/emby => /emby", &media);
    let config = Arc::get_mut(&mut proxy).unwrap();
    let unique = getrandom::u64().unwrap();
    let directory = std::env::temp_dir().join(format!("pley302-proxy-{unique:x}"));
    std::fs::create_dir(&directory).unwrap();
    let database = directory.join("playback.sqlite");
    config.login_names = Some(Arc::new(
        yingdu::library::Library::open(&database, 0).unwrap(),
    ));

    let stream = "/Videos/42/stream?UserId=uid-bob&api_key=emby-alice-token";
    let (status, _, message) = call(proxy.clone(), "GET", stream).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(message.contains("重新登录 Emby"));

    let login = Request::post("/emby/Users/AuthenticateByName")
        .header("Content-Type", "application/json")
        .body(Body::from(r#"{"Username":"Alice","Pw":"mock-password"}"#))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), login)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let (status, _, body) = call(proxy.clone(), "GET", stream).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "0123456789abcdef");
    assert_eq!(*stub.asked.lock().unwrap(), ["uid-alice:/emby/film.mkv"]);

    revoked.store(true, Ordering::Relaxed);
    let (status, _, _) = call(proxy, "GET", stream).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn retired_pley_login_and_token_cannot_be_used() {
    let host = serve(Router::new().fallback(any(|| async {
        axum::Json(serde_json::json!({
            "User": {"Id": "uid-alice", "Name": "alice"},
            "AccessToken": "pley_ct_alice",
        }))
    })))
    .await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", "https://edge.example");
    let (status, _, _) = call(proxy.clone(), "POST", "/Users/AuthenticateByName").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let (status, _, _) = call(proxy, "GET", "/Videos/42/stream?api_key=pley_ct_alice").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(stub.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn jellyfin_preserves_native_playback_and_only_proxies_authorized_mapped_direct_play() {
    let host = serve(Router::new().fallback(any(|request: Request<Body>| async move {
        match (request.method().as_str(), request.uri().path()) {
            ("GET", "/jellyfin/Users/Me") => {
                if request.headers()["authorization"] != r#"MediaBrowser Token="user-token""# {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                axum::Json(serde_json::json!({"Id": "uid-alice", "Name": "alice"})).into_response()
            }
            ("GET", "/jellyfin/Items/42" | "/jellyfin/Items/43") => {
                assert!(request.uri().query().unwrap().contains("userId=uid-alice"));
                let item = request.uri().path().rsplit('/').next().unwrap();
                axum::Json(serde_json::json!({"Id": item, "Name": "Media item"})).into_response()
            }
            ("GET", "/jellyfin/Items/44") => StatusCode::NOT_FOUND.into_response(),
            ("POST", "/jellyfin/Items/42/PlaybackInfo") => {
                assert!(request.uri().query().unwrap().contains("enableDirectPlay=false"));
                let payload = request.into_body().collect().await.unwrap().to_bytes();
                let payload: serde_json::Value = serde_json::from_slice(&payload).unwrap();
                assert_eq!(payload["DeviceProfile"]["Name"], "Jellyfin Web");
                axum::Json(serde_json::json!({"PlaySessionId":"native-session", "MediaSources":[{
                    "Id":"src-1","Path":"/mnt/115/film.mp4","SupportsDirectPlay":false,
                    "TranscodingUrl":"/videos/42/master.m3u8",
                }]})).into_response()
            }
            ("GET", "/jellyfin/Items/42/PlaybackInfo" | "/jellyfin/Items/44/PlaybackInfo") => {
                let query = request.uri().query().unwrap();
                assert!(query.contains("UserId=uid-alice"));
                assert!(!query.contains("uid-bob"));
                axum::Json(serde_json::json!({"MediaSources":[{"Id":"src-1","Path":"/mnt/115/film.mp4"}]})).into_response()
            }
            ("GET", "/jellyfin/Items/43/PlaybackInfo") => {
                axum::Json(serde_json::json!({"MediaSources":[{"Id":"src-1","Path":"/mnt/local/film.mp4"}]})).into_response()
            }
            ("GET", "/jellyfin/Videos/42/master.m3u8") => "#EXTM3U".into_response(),
            ("GET", "/jellyfin/Videos/43/stream.mp4") => "native bytes".into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }))).await;
    let (media, _) = media_server().await;
    let (mut proxy, stub) = make_proxy(&format!("{host}/jellyfin"), "/mnt/115 => /media", &media);
    let server = &mut Arc::get_mut(&mut proxy).unwrap().server;
    server.kind = Some(MediaServerKind::Jellyfin);
    server.public_address = "https://media.example/watch".into();

    let request = Request::post("/watch/Items/42/PlaybackInfo?enableDirectPlay=false")
        .header("Authorization", r#"MediaBrowser Token="user-token""#)
        .body(Body::from(r#"{"DeviceProfile":{"Name":"Jellyfin Web"}}"#))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(info["PlaySessionId"], "native-session");
    assert_eq!(info["MediaSources"][0]["SupportsDirectPlay"], false);
    assert_eq!(
        info["MediaSources"][0]["TranscodingUrl"],
        "/videos/42/master.m3u8"
    );

    let (status, _, body) = call(
        proxy.clone(),
        "GET",
        "/watch/Videos/42/stream.mp4?static=true&userId=uid-bob&api_key=user-token",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "0123456789abcdef");
    assert_eq!(*stub.asked.lock().unwrap(), ["uid-alice:/media/film.mp4"]);

    let (status, _, body) = call(
        proxy.clone(),
        "GET",
        "/jellyfin/Videos/43/stream.mp4?Static=true&api_key=user-token",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "native bytes");
    let (status, _, body) = call(
        proxy.clone(),
        "GET",
        "/watch/Videos/42/master.m3u8?api_key=user-token",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "#EXTM3U");
    let (status, _, _) = call(
        proxy,
        "GET",
        "/watch/Videos/44/stream.mp4?static=true&api_key=user-token",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(stub.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn jellyfin_websocket_forwards_legacy_query_credentials_and_tunnels_frames() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}/jellyfin", upstream.local_addr().unwrap());
    let handshake = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let request = String::from_utf8(request).unwrap();
        assert!(request.starts_with("GET /jellyfin/socket?api_key=user-token HTTP/1.1"));
        assert!(request.contains("authorization: MediaBrowser Token=\"user-token\""));
        socket.write_all(
            b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n\x81\x02ok"
        ).await.unwrap();
    });
    let (mut proxy, _) = make_proxy(&host, "", "https://edge.example");
    Arc::get_mut(&mut proxy).unwrap().server.kind = Some(MediaServerKind::Jellyfin);
    let address = serve(proxy::app(proxy)).await;
    let mut client = tokio::net::TcpStream::connect(address.trim_start_matches("http://"))
        .await
        .unwrap();
    client.write_all(
        b"GET /jellyfin/socket?api_key=user-token HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    ).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.read_to_end(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(response.starts_with(b"HTTP/1.1 101 Switching Protocols"));
    assert!(response.ends_with(b"\x81\x02ok"));
    handshake.await.unwrap();
}

fn make_proxy(host: &str, mapping: &str, url: &str) -> (Arc<Proxy>, Arc<Stub115>) {
    let server = MediaServer {
        name: "test".into(),
        host: host.to_string(),
        proxy_port: 8096,
        filepath_mapping: mapping.into(),
        ..MediaServer::default()
    };
    let stub = Arc::new(Stub115 {
        url: url.to_string(),
        bound: Mutex::new(["uid-alice", "uid-bob"].map(str::to_owned).into()),
        asked: Mutex::new(Vec::new()),
        fresh: Mutex::new(Vec::new()),
    });
    let proxy = Arc::new(Proxy {
        mapping: Mapping::new(&server),
        index: Arc::new(Mutex::new(StrmIndex::new(&[]))),
        redirects: Redirects::new(60, 2, 64),
        leases: PlaybackLeases::new(64),
        playback: Ttl::new(60),
        login_names: None,
        drive: stub.clone(),
        http: reqwest::Client::new(),
        upstream_http: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        rewrite_cors_js: false,
        trusted_proxies: Vec::new(),
        server,
    });
    (proxy, stub)
}

async fn call(
    proxy: Arc<Proxy>,
    method: &str,
    uri: &str,
) -> (StatusCode, HashMap<String, String>, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("user-agent", "SenPlayer/6.3.1")
        .body(Body::empty())
        .unwrap();
    send(proxy, request).await
}

async fn send(
    proxy: Arc<Proxy>,
    request: Request<Body>,
) -> (StatusCode, HashMap<String, String>, String) {
    let app = proxy::app(proxy);
    let response = ServiceExt::<Request<Body>>::oneshot(app, request)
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
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn playback_info_is_pointed_back_at_us() {
    let host = upstream().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let (status, _, body) =
        call(proxy, "POST", "/Items/42/PlaybackInfo?api_key=k&DeviceId=d").await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    let source = &value["MediaSources"][0];
    let path = source["Path"].as_str().unwrap();
    assert!(
        path.starts_with("http://127.0.0.1:8096/videos/42/stream?"),
        "{path}"
    );
    assert!(path.contains("MediaSourceId=src-1"));
    assert!(path.contains("PlaySessionId=upstream-session"));
    assert_eq!(source["Protocol"], "Http");
    assert_eq!(source["IsRemote"], true);
}

#[tokio::test]
async fn playback_info_reuses_the_token_sent_in_the_query() {
    let app = Router::new().fallback(any(|request: Request<Body>| async move {
        if request.uri().path() == "/Items/42/PlaybackInfo" {
            let headers = request
                .headers()
                .get_all("x-emby-token")
                .iter()
                .collect::<Vec<_>>();
            if headers.len() != 1 {
                return (StatusCode::UNAUTHORIZED, "duplicated token header").into_response();
            }
            let token = request
                .headers()
                .get("x-emby-token")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("");
            if token != "query-token" {
                return (
                    StatusCode::UNAUTHORIZED,
                    "Access token is invalid or expired.",
                )
                    .into_response();
            }
            return axum::Json(serde_json::json!({
                "MediaSources": [{
                    "Id": "src-1",
                    "Path": "/mnt/cloud/115/媒体库/电影/片.mkv",
                    "Container": "mkv",
                    "Name": "片.mkv"
                }]
            }))
            .into_response();
        }
        (StatusCode::NOT_FOUND, "no").into_response()
    }));
    let host = serve(app).await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let (status, _, _) = call(
        proxy,
        "POST",
        "/Items/42/PlaybackInfo?X-Emby-Token=query-token&UserId=u",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn seek_containers_are_redirected_like_the_rest() {
    let app = Router::new().fallback(any(|request: Request<Body>| async move {
        match request.uri().path() {
            "/Users/Me" => axum::Json(serde_json::json!({
                "Id": "uid-iso",
                "Name": "iso",
            }))
            .into_response(),
            "/Items/42/PlaybackInfo" => axum::Json(serde_json::json!({
                "MediaSources": [{
                    "Id": "src-iso",
                    "Path": "/mnt/alist/movie.iso",
                    "Container": "iso",
                    "Name": "movie.iso"
                }]
            }))
            .into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }));
    let host = serve(app).await;
    let (proxy, _) = make_proxy(
        &host,
        "/mnt/alist => https://cdn.example/files",
        "https://unused",
    );
    let (status, headers, _) = call(proxy, "GET", "/Videos/42/stream?api_key=iso-token").await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get("location").map(String::as_str),
        Some("https://cdn.example/files/movie.iso")
    );
}

#[tokio::test]
async fn emby_items_without_media_sources_fall_back_to_upstream() {
    let app = Router::new().fallback(any(|request: Request<Body>| async move {
        match request.uri().path() {
            "/Users/Me" => axum::Json(serde_json::json!({
                "Id": "uid-plain",
                "Name": "plain",
            }))
            .into_response(),
            "/Items/42/PlaybackInfo" => axum::Json(serde_json::json!({})).into_response(),
            "/Videos/42/stream" => (StatusCode::OK, "native stream").into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }));
    let host = serve(app).await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "https://unused");
    let (status, _, body) = call(
        proxy,
        "GET",
        "/Videos/42/stream?MediaSourceId=src-1&api_key=plain-token",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "native stream");
}

#[tokio::test]
async fn other_requests_are_passed_through() {
    let host = upstream().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let (status, _, body) = call(proxy, "GET", "/System/Info").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("stub"));
}

#[tokio::test]
async fn playback_metadata_uses_the_public_line_that_received_the_request() {
    use std::net::SocketAddr;

    let host = upstream().await;
    let (mut proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "");
    let settings = Arc::get_mut(&mut proxy).unwrap();
    settings.trusted_proxies = vec!["127.0.0.1".parse().unwrap()];
    settings.server.public_address = "https://legacy.example".into();
    settings.server.playback_lines = Some(
        [
            ("Main", "https://main.example/media"),
            ("Backup", "https://backup.example/alt"),
            ("Second path", "https://backup.example/second"),
        ]
        .into_iter()
        .map(|(name, address)| PlaybackLine {
            name: name.into(),
            address: address.into(),
            enabled: true,
        })
        .collect(),
    );
    for (path, authority, forwarded, expected) in [
        (
            "/media/Items/42/PlaybackInfo",
            "main.example",
            None,
            "https://main.example/media",
        ),
        (
            "/alt/Items/42/PlaybackInfo",
            "backup.example",
            None,
            "https://backup.example/alt",
        ),
        (
            "/Items/42/PlaybackInfo",
            "127.0.0.1:8096",
            Some(("backup.example", "/second")),
            "https://backup.example/second",
        ),
        (
            "/Items/42/PlaybackInfo",
            "unlisted.example",
            None,
            "http://unlisted.example",
        ),
    ] {
        let mut request = Request::get(path).header("host", authority);
        if let Some((public_host, prefix)) = forwarded {
            request = request
                .header("x-forwarded-host", public_host)
                .header("x-forwarded-proto", "https")
                .header("x-forwarded-prefix", prefix)
                .extension(ConnectInfo(
                    "127.0.0.1:31000".parse::<SocketAddr>().unwrap(),
                ));
        } else {
            request = request.header("x-forwarded-host", "untrusted.example");
        }
        let response = proxy::app(proxy.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            info["MediaSources"][0]["Path"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{expected}/videos/42/stream?"))
        );
    }
}

#[tokio::test]
async fn web_redirects_reach_the_browser_on_the_proxy_origin() {
    let host = serve(
        Router::new().fallback(any(|request: Request<Body>| async move {
            match request.uri().path() {
                "/media/" => (StatusCode::FOUND, [("location", "web/index.html")]).into_response(),
                "/media/web/index.html" => (StatusCode::OK, "Emby web app").into_response(),
                "/media/absolute" => {
                    let upstream = request.headers()["host"].to_str().unwrap();
                    let location =
                        format!("http://{upstream}/media/web/index.html?mode=web#signin");
                    (StatusCode::TEMPORARY_REDIRECT, [("location", location)]).into_response()
                }
                "/media/external" => (
                    StatusCode::FOUND,
                    [("location", "https://example.com/login")],
                )
                    .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        })),
    )
    .await;
    let (proxy, _) = make_proxy(&format!("{host}/media"), "", "https://unused");
    let (status, headers, _) = call(proxy.clone(), "GET", "/").await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers["location"], "/web/index.html");
    let (status, _, body) = call(proxy.clone(), "GET", &headers["location"]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "Emby web app");

    let (status, headers, _) = call(proxy.clone(), "GET", "/absolute").await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(headers["location"], "/web/index.html?mode=web#signin");

    let (status, headers, _) = call(proxy, "GET", "/external").await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers["location"], "https://example.com/login");
}

#[tokio::test]
async fn an_authorized_item_can_redirect_to_a_configured_http_target() {
    let host = serve(
        Router::new().fallback(any(|request: Request<Body>| async move {
            match request.uri().path() {
                "/Users/Me" => axum::Json(serde_json::json!({"Id": "uid-alice"})).into_response(),
                "/Items/42/PlaybackInfo" => axum::Json(serde_json::json!({
                    "MediaSources": [{"Id": "src-1", "Path": "/mnt/alist/电影/片.mkv"}]
                }))
                .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        })),
    )
    .await;
    let (proxy, stub) = make_proxy(
        &host,
        "/mnt/alist => https://ol.example.com/d/115",
        "https://unused",
    );
    let (status, headers, _) =
        call(proxy.clone(), "GET", "/Videos/42/stream?api_key=user-token").await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get("location").map(String::as_str),
        Some("https://ol.example.com/d/115/%E7%94%B5%E5%BD%B1/%E7%89%87.mkv")
    );
    assert!(stub.asked.lock().unwrap().is_empty());

    for route in ["d", "r"] {
        let (status, headers, _) = call(
            proxy.clone(),
            "GET",
            &format!("/{route}/mnt/alist/film.mkv"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!headers.contains_key("location"));
    }
}

#[tokio::test]
async fn emby_preserves_native_sources_and_routes_only_managed_sources() {
    let native = serde_json::json!({
        "Id": "native",
        "Path": "/mnt/native/film.mkv",
        "SupportsDirectPlay": true,
    });
    let transcode = serde_json::json!({
        "Id": "transcode",
        "Path": "/mnt/cloud/115/film.mkv",
        "SupportsDirectPlay": false,
        "SupportsTranscoding": true,
        "TranscodingUrl": "/Videos/42/master.m3u8",
    });
    let opening = serde_json::json!({
        "Id": "opening",
        "Path": "/mnt/cloud/115/live.mkv",
        "RequiresOpening": true,
        "SupportsDirectPlay": false,
    });
    let ordinary = serde_json::json!({"Id": "ordinary", "Path": "/upstream/film.mkv"});
    let managed = serde_json::json!({"Id": "managed", "Path": "/mnt/cloud/115/film.mkv"});
    let info = serde_json::json!({"MediaSources": [native, opening, ordinary, transcode, managed]});
    let host = serve(Router::new().fallback(any({
        let info = info.clone();
        move |request: Request<Body>| {
            let info = info.clone();
            async move {
                match request.uri().path() {
                    "/Users/Me" => {
                        axum::Json(serde_json::json!({"Id": "uid-alice"})).into_response()
                    }
                    "/Items/42/PlaybackInfo" => axum::Json(info).into_response(),
                    "/Videos/42/stream" => (StatusCode::OK, "native bytes").into_response(),
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }
    })))
    .await;
    let (media, _) = media_server().await;
    let (mut proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /cloud", &media);
    let settings = Arc::get_mut(&mut proxy).unwrap();
    settings.server.direct_path = "/mnt/native".into();
    settings.mapping = Mapping::new(&settings.server);

    let (status, _, body) = call(
        proxy.clone(),
        "GET",
        "/Items/42/PlaybackInfo?api_key=user-token",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rewritten: serde_json::Value = serde_json::from_str(&body).unwrap();
    for index in 0..4 {
        assert_eq!(
            rewritten["MediaSources"][index],
            info["MediaSources"][index]
        );
    }
    assert!(
        rewritten["MediaSources"][4]["Path"]
            .as_str()
            .unwrap()
            .contains("MediaSourceId=managed")
    );
    for source in ["native", "opening", "ordinary", "transcode"] {
        let (status, _, body) = call(
            proxy.clone(),
            "GET",
            &format!("/Videos/42/stream?api_key=user-token&MediaSourceId={source}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "native bytes");
    }
    let (status, _, body) = call(
        proxy,
        "GET",
        "/Videos/42/stream?api_key=user-token&MediaSourceId=managed",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "0123456789abcdef");
    assert_eq!(*stub.asked.lock().unwrap(), ["uid-alice:/cloud/film.mkv"]);
}

#[tokio::test]
async fn an_authorized_local_item_serves_ranges_and_empty_head_responses() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("yingdu-local-media-{stamp:x}"));
    std::fs::create_dir(&dir).unwrap();
    let local = dir.join("video.mp4");
    std::fs::write(&local, b"abcdef").unwrap();
    let host = serve(Router::new().fallback(any(move |request: Request<Body>| {
        let path = local.to_string_lossy().into_owned();
        async move {
            match request.uri().path() {
                "/Users/Me" => axum::Json(serde_json::json!({"Id": "uid-alice"})).into_response(),
                "/Items/42/PlaybackInfo" => axum::Json(serde_json::json!({
                    "MediaSources": [{"Id": "src-1", "Path": path}]
                }))
                .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
    })))
    .await;
    let (mut proxy, stub) = make_proxy(&host, "", "https://unused");
    let settings = Arc::get_mut(&mut proxy).unwrap();
    settings.server.local_filepath = dir.to_string_lossy().into_owned();
    settings.mapping = Mapping::new(&settings.server);
    for (method, range, status, content_range, length, bytes) in [
        (
            "GET",
            "bytes=1-3",
            StatusCode::PARTIAL_CONTENT,
            Some("bytes 1-3/6"),
            "3",
            "bcd",
        ),
        (
            "GET",
            "bytes=-2",
            StatusCode::PARTIAL_CONTENT,
            Some("bytes 4-5/6"),
            "2",
            "ef",
        ),
        (
            "GET",
            "bytes=6-",
            StatusCode::RANGE_NOT_SATISFIABLE,
            Some("bytes */6"),
            "0",
            "",
        ),
        ("HEAD", "bytes=1-3", StatusCode::OK, None, "6", ""),
    ] {
        let request = Request::builder()
            .method(method)
            .uri("/Videos/42/stream?api_key=user-token")
            .header("Range", range)
            .body(Body::empty())
            .unwrap();
        let response = proxy::app(proxy.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()["content-length"], length);
        assert_eq!(
            response
                .headers()
                .get("content-range")
                .map(|value| value.to_str().unwrap()),
            content_range
        );
        assert_eq!(
            response.into_body().collect().await.unwrap().to_bytes(),
            bytes.as_bytes()
        );
    }
    assert!(stub.asked.lock().unwrap().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_failed_upstream_is_reported_as_it_answered() {
    let host = upstream().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let (status, _, body) = call(proxy, "GET", "/videos/999/stream?MediaSourceId=src-1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("404"), "{body}");
}

#[tokio::test]
async fn host_and_x_forwarded_proto_are_forwarded_upstream() {
    let host = upstream().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let app = proxy::app(proxy);
    let request = Request::builder()
        .method("GET")
        .uri("/.well-known/oauth-authorization-server")
        .header("host", "media.example.com")
        .header("x-forwarded-proto", "https")
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app, request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["issuer"], "https://media.example.com");
}

#[tokio::test]
async fn upstream_redirects_in_passthrough_are_not_followed() {
    let host = upstream().await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let (status, headers, _) = call(proxy, "GET", "/oauth/authorize").await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get("location").map(String::as_str),
        Some("pley://callback?code=abc")
    );
}
