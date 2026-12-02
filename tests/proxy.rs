//! The proxy end to end: a stand-in Emby upstream, a stand-in 115, and the
//! requests a player actually makes.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::any;
use http_body_util::BodyExt;
use pley302::cache::{Redirects, Ttl};
use pley302::config::EmbyServer;
use pley302::mapping::{Mapping, StrmIndex, Target};
use pley302::proxy::{self, Proxy};
use pley302::resolver::Resolver;
use tower::ServiceExt;

struct Stub115 {
    url: String,
    bound: Mutex<HashSet<String>>,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl Resolver for Stub115 {
    async fn resolve_for_user(
        &self,
        target: &Target,
        _agent: &str,
        _fresh: bool,
        user_id: &str,
    ) -> Result<Option<String>, String> {
        if !self.bound.lock().unwrap().contains(user_id) {
            return Ok(None);
        }
        self.asked
            .lock()
            .unwrap()
            .push(format!("{user_id}:{}", target.value));
        Ok(Some(format!("{}/{}", self.url, user_id)))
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
                "MediaSources": [{
                    "Id": "src-1",
                    "Path": "/mnt/cloud/115/媒体库/电影/片.mkv",
                    "Container": "mkv",
                    "Name": "片.mkv"
                }]
            }))
            .into_response(),
            "/System/Info" => axum::Json(serde_json::json!({"ServerName": "stub"})).into_response(),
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
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", "https://edge.example");

    let (status, headers, _) = call(
        proxy.clone(),
        "GET",
        "/emby/Videos/42/stream?DeviceId=shared&UserId=uid-bob&Username=bob&api_key=alice-session",
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers["location"], "https://edge.example/uid-alice");
    let (status, headers, _) = call(
        proxy.clone(),
        "GET",
        "/Videos/42/stream?DeviceId=shared&UserId=alice&api_key=bob-session",
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers["location"], "https://edge.example/uid-bob");
    let (status, headers, _) = call(
        proxy.clone(),
        "GET",
        "/Videos/42/stream?DeviceId=shared&api_key=alice-session",
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers["location"], "https://edge.example/uid-alice");
    assert_eq!(
        *stub.asked.lock().unwrap(),
        [
            "uid-alice:/film.mkv",
            "uid-bob:/film.mkv",
            "uid-alice:/film.mkv"
        ]
    );

    allow_alice.store(false, Ordering::Relaxed);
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

    stub.bound.lock().unwrap().remove("uid-bob");
    let (status, _, message) = call(proxy, "GET", "/Videos/42/stream?api_key=bob-session").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(message.contains("自己的 115 账号"));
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
    let (mut proxy, stub) = make_proxy(
        &host,
        "/CloudNAS/CloudDrive/115open/emby => /emby",
        "https://edge.example",
    );
    let config = Arc::get_mut(&mut proxy).unwrap();
    let unique = getrandom::u64().unwrap();
    let directory = std::env::temp_dir().join(format!("pley302-proxy-{unique:x}"));
    std::fs::create_dir(&directory).unwrap();
    let database = directory.join("playback.sqlite");
    config.login_names = Some(Arc::new(
        pley302::library::Library::open(&database, 0).unwrap(),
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

    let (status, headers, _) = call(proxy.clone(), "GET", stream).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers["location"], "https://edge.example/uid-alice");
    assert_eq!(*stub.asked.lock().unwrap(), ["uid-alice:/emby/film.mkv"]);

    revoked.store(true, Ordering::Relaxed);
    let (status, _, _) = call(proxy, "GET", stream).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn pley_uses_the_verified_user_id_instead_of_the_display_name() {
    let host = serve(
        Router::new().fallback(any(|request: Request<Body>| async move {
            match request.uri().path() {
                "/Users/AuthenticateByName" => axum::Json(serde_json::json!({
                    "User": {"Id": "uid-alice", "Name": "bob"},
                    "AccessToken": "pley_ct_alice",
                }))
                .into_response(),
                "/Users/Me" => axum::Json(serde_json::json!({"Id": "uid-alice", "Name": "bob"}))
                    .into_response(),
                "/Items/42/PlaybackInfo" => axum::Json(serde_json::json!({"MediaSources": [{
                    "Id": "src-1",
                    "Path": "/mnt/cloud/115/film.mkv",
                }]}))
                .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        })),
    )
    .await;
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "https://edge.example");
    let stream = "/Videos/42/stream?api_key=pley_ct_alice";
    let (status, headers, _) = call(proxy, "GET", stream).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers["location"], "https://edge.example/uid-alice");
}

fn make_proxy(host: &str, mapping: &str, url: &str) -> (Arc<Proxy>, Arc<Stub115>) {
    let server = EmbyServer {
        name: "test".into(),
        host: host.to_string(),
        proxy_port: 8096,
        filepath_mapping: mapping.into(),
        ..EmbyServer::default()
    };
    let stub = Arc::new(Stub115 {
        url: url.to_string(),
        bound: Mutex::new(["uid-alice", "uid-bob"].map(str::to_owned).into()),
        asked: Mutex::new(Vec::new()),
    });
    let proxy = Arc::new(Proxy {
        mapping: Mapping::new(&server),
        index: Mutex::new(StrmIndex::new(&[])),
        redirects: Redirects::new(60, 2, 64),
        playback: Ttl::new(60),
        login_names: None,
        v115: stub.clone(),
        http: reqwest::Client::new(),
        rewrite_cors_js: false,
        verify: false,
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
    let app = proxy::app(proxy);
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("user-agent", "SenPlayer/6.3.1")
        .body(Body::empty())
        .unwrap();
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
    assert_eq!(source["Protocol"], "Http");
    assert_eq!(source["IsRemote"], true);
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
async fn an_http_mapping_redirects_without_asking_115() {
    let host = upstream().await;
    let (proxy, stub) = make_proxy(
        &host,
        "/mnt/alist => https://ol.example.com/d/115",
        "https://unused",
    );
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
    let (proxy, _) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let (status, _, body) = call(proxy, "GET", "/videos/999/stream?MediaSourceId=src-1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("404"), "{body}");
}
