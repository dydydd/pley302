use std::collections::HashMap;
use std::path::PathBuf;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::any;
use diesel::{Connection, RunQueryDsl, SqliteConnection, sql_types::Text};
use pley302::admin::{self, Runtime};
use pley302::config::{Config, EmbyServer};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN: &str = "portal-test-token";

struct TempDir(PathBuf);

impl TempDir {
    fn create() -> Self {
        let dir =
            std::env::temp_dir().join(format!("pley302-portal-{:x}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn mock_media(request: Request<Body>) -> axum::response::Response {
    let path = request.uri().path();
    if path == "/Users/AuthenticateByName" {
        let raw = to_bytes(request.into_body(), 2048).await.unwrap();
        let data: Value = serde_json::from_slice(&raw).unwrap();
        let name = data["Username"].as_str().unwrap();
        return axum::Json(json!({"User":{"Id":name,"Name":name},"AccessToken":name}))
            .into_response();
    }
    if path == "/System/Info/Public" {
        return axum::Json(json!({"ServerName":"Example"})).into_response();
    }
    let Some(token) = request
        .headers()
        .get("X-Emby-Token")
        .and_then(|value| value.to_str().ok())
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let items = format!("/Users/{token}/Items");
    let movie = json!({
        "Id":"movie-one","Type":"Movie","Name":"Library movie","Overview":"From the upstream library",
        "ImageTags":{"Primary":"tag"},"PremiereDate":"2020-01-02T00:00:00Z","Genres":["Drama"]
    });
    match path.strip_prefix(&items) {
        Some("") => {
            let args: HashMap<_, _> = url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes()).collect();
            if args.get("IncludeItemTypes").is_some_and(|kind| kind == "Movie") {
                axum::Json(json!({"Items":[movie],"TotalRecordCount":17})).into_response()
            } else {
                axum::Json(json!({"Items":[],"TotalRecordCount":6})).into_response()
            }
        }
        Some("/movie-one") => axum::Json(movie).into_response(),
        Some("/Latest") => axum::Json(json!([{"Id":"episode-one","Type":"Episode","Name":"Pilot","SeriesName":"Example series"}])).into_response(),
        _ if path == "/Items/movie-one/Images/Primary" => (
            StatusCode::OK, [(header::CONTENT_TYPE, "image/png")], "test image"
        ).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn setup(dir: &TempDir) -> (Router, String) {
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", upstream.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(upstream, Router::new().fallback(any(mock_media)))
            .await
            .unwrap();
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut config = Config::default();
    config.server.host = "127.0.0.1".into();
    config.server.admin_token = ADMIN.into();
    let database = dir.0.join("data.sqlite");
    config.server.file_id_cache_file = database.to_str().unwrap().into();
    config.emby_servers = vec![EmbyServer {
        host: host.clone(),
        proxy_port: port,
        public_address: "https://media.example/".into(),
        ..EmbyServer::default()
    }];
    let runtime = Runtime::new(dir.0.join("config.yaml"), config).unwrap();
    runtime.start().await.unwrap();
    let mut conn = SqliteConnection::establish(database.to_str().unwrap()).unwrap();
    diesel::sql_query(
        "INSERT INTO media_requests (id,server,user_id,username,kind,tmdb_id,title,poster,status,note,created_at,updated_at)
         VALUES (1,?1,'alice','alice','movie',27205,'First ticket','','pending','',1,1),
                (2,?1,'alice','alice','movie',11,'Second ticket','','approved','',2,2)",
    ).bind::<Text, _>(&host).execute(&mut conn).unwrap();
    (admin::app(runtime), port.to_string())
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    identity: Option<&str>,
    body: Value,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(identity) = identity {
        if identity == ADMIN {
            request = request.header(header::AUTHORIZATION, format!("Bearer {ADMIN}"));
        } else {
            request = request.header(header::COOKIE, identity);
        }
    }
    let body = if body.is_null() {
        Body::empty()
    } else {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(body.to_string())
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (parts.status, parts.headers, json)
}

async fn login(app: &Router, port: &str, name: &str) -> String {
    let (status, headers, _) = request(
        app,
        "POST",
        "/api/portal/login",
        None,
        json!({"server":port.parse::<u16>().unwrap(),"username":name,"password":"mock"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn local_admin_login_has_a_separate_entry_point() {
    let dir = TempDir::create();
    let (app, port) = setup(&dir).await;
    let (status, headers, _) = request(&app, "GET", "/admin", None, Value::Null).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/admin/login");
    assert_eq!(
        request(&app, "GET", "/admin/login", None, Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    let (_, _, sources) = request(&app, "GET", "/api/portal/servers", None, Value::Null).await;
    assert_eq!(sources["servers"].as_array().unwrap().len(), 1);
    assert_eq!(sources["local_login"], true);

    let media = login(&app, &port, "alice").await;
    let (status, headers, _) = request(&app, "GET", "/admin", Some(&media), Value::Null).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/portal");

    let (status, headers, _) = request(
        &app,
        "POST",
        "/api/portal/login",
        None,
        json!({"server":0,"username":"admin","password":ADMIN}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let local = headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let (_, _, profile) = request(&app, "GET", "/api/portal/me", Some(local), Value::Null).await;
    assert_eq!(profile["role"], "admin");
    assert_eq!(profile["media"], false);
    assert_eq!(
        request(&app, "GET", "/admin", Some(local), Value::Null)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn media_library_and_favorites_follow_the_logged_in_user() {
    let dir = TempDir::create();
    let (app, port) = setup(&dir).await;
    let alice = login(&app, &port, "alice").await;
    let bob = login(&app, &port, "bob").await;
    let auth = Some(alice.as_str());

    let (status, _, library) = request(&app, "GET", "/api/portal/library", auth, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(library["movie_count"], 17);
    assert_eq!(library["series_count"], 6);
    assert_eq!(library["series"][0]["title"], "Example series · Pilot");
    assert_eq!(library["movies"][0]["kind"], "movie");
    assert_eq!(library["series"][0]["kind"], "tv");
    let detail = request(
        &app,
        "GET",
        "/api/portal/media?library_id=movie-one",
        auth,
        Value::Null,
    )
    .await
    .2;
    assert_eq!(detail["item"]["date"], "2020-01-02");
    assert_eq!(detail["item"]["genres"], json!(["Drama"]));
    assert_eq!(detail["item"]["in_library"], true);
    let image = request(
        &app,
        "GET",
        "/api/portal/library/movie-one/poster",
        auth,
        Value::Null,
    )
    .await;
    assert_eq!(image.0, StatusCode::OK);
    assert_eq!(image.1[header::CONTENT_TYPE], "image/png");
    let lines = request(&app, "GET", "/api/portal/lines", auth, Value::Null)
        .await
        .2;
    assert_eq!(lines["items"][0]["online"], true);
    assert_eq!(
        lines["items"][0]["public_address"],
        "https://media.example/"
    );

    for _ in 0..2 {
        assert_eq!(
            request(
                &app,
                "POST",
                "/api/portal/favorites",
                auth,
                json!({"library_id":"movie-one"})
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let own = request(
        &app,
        "GET",
        "/api/portal/favorites?kind=movie",
        auth,
        Value::Null,
    )
    .await
    .2;
    assert_eq!(own["stats"], json!({"total":1,"movie":1,"tv":0,"rated":0}));
    assert_eq!(own["items"][0]["key"], "library:movie-one");
    let other = request(
        &app,
        "GET",
        "/api/portal/favorites",
        Some(&bob),
        Value::Null,
    )
    .await
    .2;
    assert_eq!(other["stats"]["total"], 0);
    let path = "/api/portal/favorites/library%3Amovie-one";
    assert_eq!(
        request(&app, "DELETE", path, Some(&bob), Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let own = request(&app, "GET", "/api/portal/favorites", auth, Value::Null)
        .await
        .2;
    assert_eq!(own["stats"]["total"], 1);
    assert_eq!(
        request(&app, "DELETE", path, auth, Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
    let own = request(&app, "GET", "/api/portal/favorites", auth, Value::Null)
        .await
        .2;
    assert_eq!(own["stats"]["total"], 0);
}

async fn inbox(app: &Router, user: &str) -> Value {
    request(app, "GET", "/api/portal/notices", Some(user), Value::Null)
        .await
        .2
}

#[tokio::test]
async fn joining_and_processing_a_ticket_notifies_only_its_participants() {
    let dir = TempDir::create();
    let (app, port) = setup(&dir).await;
    let alice = login(&app, &port, "alice").await;
    let bob = login(&app, &port, "bob").await;
    let other = login(&app, &port, "other").await;
    let admin = Some(ADMIN);
    let support = Some(bob.as_str());

    let joined = request(
        &app,
        "POST",
        "/api/portal/requests",
        support,
        json!({"kind":"movie","tmdb_id":27205}),
    )
    .await;
    assert_eq!(joined.0, StatusCode::OK);
    assert_eq!(joined.2["id"], 1);
    assert_eq!(joined.2["joined"], true);
    assert!(joined.2.get("server").is_none());
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/portal/requests/1/support",
            support,
            Value::Null
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let public = request(
        &app,
        "GET",
        "/api/portal/requests/active",
        Some(&other),
        Value::Null,
    )
    .await
    .2;
    assert_eq!(public["items"][0]["id"], 1);
    assert_eq!(public["total"], 2);
    assert_eq!(public["items"][0]["support_count"], 1);
    assert!(public["items"][0].get("note").is_none());
    let sorted = request(
        &app,
        "GET",
        "/api/v1/requests?sort=support",
        admin,
        Value::Null,
    )
    .await
    .2;
    assert_eq!(sorted["items"][0]["id"], 1);
    let mine = request(&app, "GET", "/api/portal/requests", support, Value::Null)
        .await
        .2;
    assert_eq!(mine["total"], 1);
    assert_eq!(mine["items"][0]["joined"], true);

    let invalid = request(
        &app,
        "PATCH",
        "/api/v1/requests/1",
        admin,
        json!({"status":"unknown","note":"","updated_at":1}),
    )
    .await;
    assert_eq!(invalid.0, StatusCode::BAD_REQUEST);
    assert_eq!(invalid.2["error"], "请选择处理结果，处理说明最多 500 字");

    let mut version = 1;
    for status in ["approved", "fulfilled", "rejected"] {
        let result = request(
            &app,
            "PATCH",
            "/api/v1/requests/1",
            admin,
            json!({"status":status,"note":"Checked","updated_at":version}),
        )
        .await;
        assert_eq!(result.0, StatusCode::OK);
        assert_eq!(result.2["status"], status);
        assert_eq!(result.2["kind"], "movie");
        version = result.2["updated_at"].as_i64().unwrap();
    }

    let announcement = json!({"title":"Public announcement","body":"Visible to all media users"});
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/v1/announcements",
            support,
            announcement.clone()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(&app, "POST", "/api/v1/announcements", admin, announcement)
            .await
            .0,
        StatusCode::CREATED
    );
    let notices = inbox(&app, &bob).await;
    assert_eq!(notices["unread"], 4);
    assert_eq!(notices["items"][0]["title"], "Public announcement");
    assert_eq!(inbox(&app, &other).await["unread"], 1);
    assert_eq!(
        request(&app, "POST", "/api/portal/notices/read", support, json!({}))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(inbox(&app, &bob).await["unread"], 0);
    assert_eq!(inbox(&app, &alice).await["unread"], 4);
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/portal/requests/1/support",
            Some(&other),
            Value::Null
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}
