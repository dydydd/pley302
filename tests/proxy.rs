//! The proxy end to end: a stand-in Emby upstream, a stand-in 115, and the
//! requests a player actually makes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::any;
use http_body_util::BodyExt;
use pley302::cache::{PinnedLinks, Redirects, Ttl};
use pley302::config::EmbyServer;
use pley302::mapping::{Mapping, StrmIndex, Target};
use pley302::proxy::{self, Proxy};
use pley302::resolver::Resolver;
use tower::ServiceExt;

struct Stub115 {
    url: String,
    asked: Mutex<Vec<String>>,
    fresh: Mutex<Vec<bool>>,
}

#[async_trait]
impl Resolver for Stub115 {
    async fn resolve(&self, target: &Target, _agent: &str, fresh: bool) -> Result<String, String> {
        self.asked.lock().unwrap().push(target.value.clone());
        self.fresh.lock().unwrap().push(fresh);
        Ok(self.url.clone())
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
        asked: Mutex::new(Vec::new()),
        fresh: Mutex::new(Vec::new()),
    });
    let proxy = Arc::new(Proxy {
        mapping: Mapping::new(&server),
        index: Mutex::new(StrmIndex::new(&[])),
        redirects: Redirects::new(60, 2, 64),
        pins: PinnedLinks::new(64),
        playback: Ttl::new(60),
        v115: stub.clone(),
        http: reqwest::Client::new(),
        upstream_http: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        rewrite_cors_js: false,
        prefetch: false,
        verify: false,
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
async fn play_answers_with_a_redirect_to_the_edge() {
    let host = upstream().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/片.mkv");
    let (status, headers, _) = call(proxy, "GET", "/videos/42/stream?MediaSourceId=src-1").await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get("location").map(String::as_str),
        Some("https://cdn.example/%E7%89%87.mkv")
    );
    assert_eq!(
        stub.asked.lock().unwrap().as_slice(),
        ["/媒体库/电影/片.mkv".to_string()]
    );
}

#[tokio::test]
async fn the_second_play_reuses_the_minted_link() {
    let host = upstream().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let _ = call(
        proxy.clone(),
        "GET",
        "/videos/42/stream?MediaSourceId=src-1",
    )
    .await;
    let _ = call(proxy, "GET", "/videos/42/stream?MediaSourceId=src-1").await;
    assert_eq!(stub.asked.lock().unwrap().len(), 1, "one mint, two answers");
}

#[tokio::test]
async fn a_changed_client_network_keeps_the_pinned_link() {
    let host = upstream().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let uri = "/videos/42/stream?MediaSourceId=src-1&DeviceId=device-1";
    for peer in ["198.51.100.10:31000", "203.0.113.20:32000"] {
        let request = Request::get(uri)
            .header("user-agent", "SenPlayer/6.3.1")
            .extension(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()))
            .body(Body::empty())
            .unwrap();
        let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
    }
    assert_eq!(*stub.fresh.lock().unwrap(), [false]);
    assert_eq!(stub.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_changed_forwarded_client_network_keeps_the_pinned_link_behind_nginx() {
    let host = upstream().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let uri = "/videos/42/stream?MediaSourceId=src-1&DeviceId=device-1";
    for forwarded in ["198.51.100.10", "203.0.113.20"] {
        let request = Request::get(uri)
            .header("user-agent", "SenPlayer/6.3.1")
            .header("x-real-ip", forwarded)
            .extension(ConnectInfo(
                "127.0.0.1:31000".parse::<std::net::SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap();
        let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
    }
    assert_eq!(*stub.fresh.lock().unwrap(), [false]);
    assert_eq!(stub.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_stopped_playback_keeps_its_link_when_playback_resumes() {
    let host = upstream().await;
    let (proxy, stub) = make_proxy(&host, "/mnt/cloud/115 => /", "https://cdn.example/x.mkv");
    let stream = "/videos/42/stream?MediaSourceId=src-1&DeviceId=device-1";

    let request = Request::get(stream)
        .header("user-agent", "SenPlayer/6.3.1")
        .header("x-real-ip", "198.51.100.10")
        .extension(ConnectInfo(
            "127.0.0.1:31000".parse::<std::net::SocketAddr>().unwrap(),
        ))
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);

    let event = serde_json::json!({
        "ItemId": "42",
        "MediaSourceId": "src-1",
        "DeviceId": "device-1"
    })
    .to_string();
    let request = Request::post("/Sessions/Playing?DeviceId=device-1")
        .header("user-agent", "SenPlayer/6.3.1")
        .header("content-type", "application/json")
        .header("x-real-ip", "198.51.100.10")
        .extension(ConnectInfo(
            "127.0.0.1:31000".parse::<std::net::SocketAddr>().unwrap(),
        ))
        .body(Body::from(event.clone()))
        .unwrap();
    let _ = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), request)
        .await
        .unwrap();

    let request = Request::get(stream)
        .header("user-agent", "SenPlayer/6.3.1")
        .header("x-real-ip", "203.0.113.20")
        .extension(ConnectInfo(
            "127.0.0.1:32000".parse::<std::net::SocketAddr>().unwrap(),
        ))
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(*stub.fresh.lock().unwrap(), [false]);
    assert_eq!(stub.asked.lock().unwrap().len(), 1);

    let request = Request::post("/Sessions/Playing/Stopped?DeviceId=device-1")
        .header("user-agent", "SenPlayer/6.3.1")
        .header("content-type", "application/json")
        .header("x-real-ip", "203.0.113.20")
        .extension(ConnectInfo(
            "127.0.0.1:32000".parse::<std::net::SocketAddr>().unwrap(),
        ))
        .body(Body::from(event))
        .unwrap();
    let _ = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), request)
        .await
        .unwrap();

    let request = Request::get(stream)
        .header("user-agent", "SenPlayer/6.3.1")
        .header("x-real-ip", "203.0.113.20")
        .extension(ConnectInfo(
            "127.0.0.1:32000".parse::<std::net::SocketAddr>().unwrap(),
        ))
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(proxy::app(proxy.clone()), request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(*stub.fresh.lock().unwrap(), [false]);
    assert_eq!(stub.asked.lock().unwrap().len(), 1);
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
