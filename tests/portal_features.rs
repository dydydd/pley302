use std::collections::HashMap;
use std::path::PathBuf;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::any;
use diesel::connection::SimpleConnection;
use diesel::{Connection, RunQueryDsl, SqliteConnection, sql_types::Text};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use yingdu::admin::{self, Runtime};
use yingdu::config::{Config, MediaServer};
use yingdu::library::Library;

const PASSWORD: &str = "portal-test-password";
const ADMIN: &str = "0011223344556677001122334455667700112233445566770011223344556677";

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
    if path == "/Sessions" && token == "fixture-management" {
        return axum::Json(json!([
            {"Id":"s1","UserId":"alice","UserName":"Alice","DeviceId":"tv-1","DeviceName":"客厅电视","Client":"Infuse",
             "RemoteEndPoint":"192.168.1.21:2333",
             "PlayState":{"PositionTicks":900_000_000,"PlayMethod":"DirectPlay"},
             "NowPlayingItem":{"Id":"movie-one","Name":"Library movie","Type":"Movie","RunTimeTicks":3_600_000_000_i64,"ImageTags":{"Primary":"tag"}}},
            {"Id":"s2","UserId":"bob","UserName":"Bob","DeviceId":"tv-2","Client":"VidHub",
             "RemoteEndPoint":"[fd12::1]:5050","PlayState":{"IsPaused":true},
             "NowPlayingItem":{"Id":"show-02","Name":"Pilot","Type":"Episode","SeriesName":"Example Show",
               "ParentIndexNumber":1,"IndexNumber":2,"SeriesId":"example-series","SeriesPrimaryImageTag":"series"}}
        ])).into_response();
    }
    if matches!(path, "/Users/Me" | "/Users/alice") && token == "alice" {
        return axum::Json(json!({"Id":"alice","Name":"Alice"})).into_response();
    }
    if path == "/Sessions/Playing" && token == "alice" {
        return StatusCode::NO_CONTENT.into_response();
    }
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
    config.server.admin_api_token_hash = format!("{:x}", Sha256::digest(ADMIN));
    config
        .server
        .trusted_proxies
        .push("127.0.0.1".parse().unwrap());
    let database = dir.0.join("data.sqlite");
    config.server.file_id_cache_file = database.to_str().unwrap().into();
    config.emby_servers = vec![MediaServer {
        host: host.clone(),
        proxy_port: port,
        public_address: "https://media.example/".into(),
        management_api_key: Some("fixture-management".into()),
        ..MediaServer::default()
    }];
    let legacy_path = dir.0.join("config.yaml");
    let mut legacy: serde_yaml::Value = serde_yaml::to_value(&config).unwrap();
    legacy["server"]["admin_token"] = serde_yaml::Value::String(PASSWORD.into());
    std::fs::write(&legacy_path, serde_yaml::to_string(&legacy).unwrap()).unwrap();
    let runtime = Runtime::open(Some(&database), Some(&legacy_path)).unwrap();
    assert!(runtime.setup_code().is_none());
    std::fs::remove_file(legacy_path).unwrap();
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
        if !identity.contains('=') {
            request = request.header(header::AUTHORIZATION, format!("Bearer {identity}"));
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
async fn media_admin_requires_an_active_upstream_identity_and_cannot_edit_global_settings() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let revoked = Arc::new(AtomicBool::new(false));
    let state = revoked.clone();
    let media = Router::new().fallback(any(move |request: Request<Body>| {
        let state = state.clone();
        async move {
            if state.load(Ordering::Relaxed) && request.uri().path() == "/Users/alice" {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            mock_media(request).await
        }
    }));
    let upstream = tokio::spawn(async move { axum::serve(listener, media).await.unwrap() });
    let dir = TempDir::create();
    let database = dir.0.join("medias.sqlite");
    let config_path = dir.0.join("medias.yaml");
    let config = Config {
        server: yingdu::config::Server {
            file_id_cache_file: database.to_string_lossy().into_owned(),
            ..Default::default()
        },
        emby_servers: vec![MediaServer {
            host,
            portal_admins: vec!["alice".into()],
            ..MediaServer::default()
        }],
        ..Default::default()
    };
    std::fs::write(&config_path, serde_yaml::to_string(&config).unwrap()).unwrap();
    let app = admin::app(Runtime::open(Some(&database), Some(&config_path)).unwrap());
    let cookie = login(&app, "8098", "alice").await;
    let settings = "/api/v1/settings";
    assert_eq!(
        request(&app, "GET", settings, Some(&cookie), Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "POST", settings, Some(&cookie), json!({}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    revoked.store(true, Ordering::Relaxed);
    assert_eq!(
        request(&app, "GET", settings, Some(&cookie), Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    upstream.abort();
}

#[tokio::test]
async fn first_run_creates_one_admin_and_recovers_it_from_sqlite() {
    let dir = TempDir::create();
    let database = dir.0.join("data.sqlite");
    let legacy = dir.0.join("config.yaml");
    let runtime = Runtime::open(Some(&database), Some(&legacy)).unwrap();
    let code = runtime.setup_code().unwrap().to_owned();
    let app = admin::app(runtime);
    for path in ["/", "/admin", "/admin/login"] {
        let (status, headers, _) = request(&app, "GET", path, None, Value::Null).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], "/setup");
    }
    assert_eq!(
        request(&app, "GET", "/setup", None, Value::Null).await.0,
        StatusCode::OK
    );

    let setup = "/api/portal/setup";
    let mut form = json!({"code":"wrong", "username":"operator", "password":"fixture-password"});
    assert_eq!(
        request(&app, "POST", setup, None, form.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    form["code"] = json!(code);
    let (first, second) = tokio::join!(
        request(&app, "POST", setup, None, form.clone()),
        request(&app, "POST", setup, None, form.clone()),
    );
    assert!(matches!(
        (first.0, second.0),
        (StatusCode::NO_CONTENT, StatusCode::CONFLICT)
            | (StatusCode::CONFLICT, StatusCode::NO_CONTENT)
    ));
    assert!(!legacy.exists());
    drop(app);

    // A leftover YAML must not be consulted after the database has settings.
    std::fs::write(&legacy, "invalid: [").unwrap();
    let runtime = Runtime::open(Some(&database), Some(&legacy)).unwrap();
    assert!(runtime.setup_code().is_none());
    let app = admin::app(runtime);
    let (status, headers, _) = request(&app, "GET", "/setup", None, Value::Null).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/admin/login");
    let login = json!({"server":0,"username":"operator","password":"fixture-password"});
    let (status, headers, _) = request(&app, "POST", "/api/portal/login", None, login).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.contains_key(header::SET_COOKIE));
    assert_eq!(std::fs::read_to_string(legacy).unwrap(), "invalid: [");
}

#[test]
fn existing_sqlite_settings_rewrite_the_legacy_password_without_creating_an_api_token() {
    let dir = TempDir::create();
    let database = dir.0.join("previous.sqlite");
    let _ = Library::open(&database, 0).unwrap();
    let mut conn = SqliteConnection::establish(database.to_str().unwrap()).unwrap();
    diesel::sql_query("INSERT INTO settings (id, config, configured) VALUES (1, ?1, 1)")
        .bind::<Text, _>(json!({"server": {"admin_token": PASSWORD}}).to_string())
        .execute(&mut conn)
        .unwrap();

    let runtime = Runtime::open(Some(&database), Some(&dir.0.join("missing.yaml"))).unwrap();
    let server = runtime.config().server;
    assert!(server.admin_token.is_empty());
    assert!(server.admin_password_hash.starts_with("$argon2id$"));
    assert!(server.admin_api_token_hash.is_empty());

    #[derive(diesel::QueryableByName)]
    struct Row {
        #[diesel(sql_type = Text)]
        config: String,
    }

    let stored = diesel::sql_query("SELECT config FROM settings WHERE id = 1")
        .get_result::<Row>(&mut conn)
        .unwrap();
    assert!(!stored.config.contains(PASSWORD));
    assert!(!stored.config.contains("\"admin_token\""));
}

#[test]
fn imports_legacy_settings_in_place_and_preserves_existing_data() {
    let dir = TempDir::create();
    let database = dir.0.join("old.sqlite");
    let legacy = dir.0.join("old.yaml");
    let _ = Library::open(&database, 0).unwrap();
    let mut conn = SqliteConnection::establish(database.to_str().unwrap()).unwrap();
    conn.batch_execute(concat!(
        include_str!("../migrations/00000000000018_settings/down.sql"),
        "DELETE FROM __diesel_schema_migrations WHERE version = '00000000000018';"
    ))
    .unwrap();
    diesel::sql_query(
        "INSERT INTO media_requests (server,user_id,username,kind,tmdb_id,title,poster,status,note,created_at,updated_at)
         VALUES ('http://upstream','alice','alice','movie',11,'Existing ticket','','pending','',1,1)",
    )
    .execute(&mut conn)
    .unwrap();
    let legacy_text = format!(
        "server:\n  admin_token: {PASSWORD}\n  file_id_cache_file: {}\nemby_servers:\n  - name: Legacy Emby\n    switch: false\n",
        serde_json::to_string(&database.to_str().unwrap()).unwrap()
    );
    std::fs::write(&legacy, &legacy_text).unwrap();

    let runtime = Runtime::open(Some(&database), Some(&legacy)).unwrap();
    let config = runtime.config();
    assert!(runtime.setup_code().is_none());
    assert!(config.server.admin_token.is_empty());
    assert!(config.server.admin_password_hash.starts_with("$argon2id$"));
    assert_eq!(config.emby_servers[0].name, "Legacy Emby");
    assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_text);
    drop(runtime);
    std::fs::remove_file(&legacy).unwrap();

    let saved = Runtime::open(Some(&database), Some(&legacy))
        .unwrap()
        .config();
    assert_eq!(saved.emby_servers[0].name, "Legacy Emby");
    #[derive(diesel::QueryableByName)]
    struct RequestTitle {
        #[diesel(sql_type = Text)]
        title: String,
    }
    let ticket: RequestTitle = diesel::sql_query("SELECT title FROM media_requests")
        .get_result(&mut conn)
        .unwrap();
    assert_eq!(ticket.title, "Existing ticket");
}

#[tokio::test]
async fn publishes_only_admin_configured_lines_and_keeps_legacy_address_compatible() {
    let dir = TempDir::create();
    let (app, port) = setup(&dir).await;
    let cookie = login(&app, &port, "alice").await;
    let (_, _, legacy) =
        request(&app, "GET", "/api/portal/lines", Some(&cookie), Value::Null).await;
    assert_eq!(
        legacy["items"][0]["public_address"],
        "https://media.example/"
    );
    let (_, _, settings) = request(&app, "GET", "/api/v1/settings", Some(ADMIN), Value::Null).await;
    let mut servers = settings["data"]["emby_servers"].clone();
    servers[0]["playback_lines"] = json!([
        {"name":"主线路", "address":"https://main.example/emby"},
        {"name":"备用线路", "address":"https://backup.example/"},
        {"name":"内部", "address":"http://127.0.0.1:8096", "enabled":false}
    ]);
    let (status, _, saved) = request(
        &app,
        "POST",
        "/api/v1/settings",
        Some(ADMIN),
        json!({"emby_servers":servers}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, _, published) =
        request(&app, "GET", "/api/portal/lines", Some(&cookie), Value::Null).await;
    let published = published["items"].as_array().unwrap();
    assert_eq!(published.len(), 2);
    assert_eq!(published[0]["name"], "主线路");
    assert_eq!(published[0]["public_address"], "https://main.example/emby");
    assert_eq!(published[1]["public_address"], "https://backup.example/");
    assert_eq!(published[0]["port"], published[1]["port"]);
    assert_eq!(published[0]["online"], true);
    let saved = Library::open(&dir.0.join("data.sqlite"), 0)
        .unwrap()
        .settings()
        .unwrap()
        .unwrap();
    assert!(!dir.0.join("config.yaml").exists());
    assert_eq!(
        saved.emby_servers[0].playback_lines.as_ref().unwrap().len(),
        3
    );

    servers[0]["playback_lines"] = json!([]);
    let (status, _, _) = request(
        &app,
        "POST",
        "/api/v1/settings",
        Some(ADMIN),
        json!({"emby_servers":servers}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, empty) = request(&app, "GET", "/api/portal/lines", Some(&cookie), Value::Null).await;
    assert_eq!(empty["items"], json!([]));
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
        json!({"server":0,"username":"admin","password":PASSWORD}),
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
        request(&app, "GET", "/api/v1/settings", Some(PASSWORD), Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let rotate = "/api/v1/settings/api-token";
    assert_eq!(
        request(&app, "POST", rotate, Some(ADMIN), Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, headers, body) = request(&app, "POST", rotate, Some(local), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let token = body["data"]["token"].as_str().unwrap();
    assert_eq!(
        request(&app, "GET", "/api/v1/settings", Some(token), Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "GET", "/api/v1/settings", Some(ADMIN), Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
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

#[tokio::test]
async fn playback_details_require_local_admin_and_use_the_authenticated_proxy_address() {
    let dir = TempDir::create();
    let (app, port) = setup(&dir).await;
    let alice = login(&app, &port, "alice").await;
    let path = format!("/api/v1/accounts/{port}/playback");
    let poster = format!("{path}/poster/movie-one");
    let http = reqwest::Client::new();
    let observed = http
        .post(format!("http://127.0.0.1:{port}/Sessions/Playing"))
        .header(
            "X-Emby-Authorization",
            "MediaBrowser Client=Infuse, DeviceId=tv-1, Token=alice",
        )
        .header("X-Emby-Token", "alice")
        .header("X-Forwarded-For", "203.0.113.10, 1.1.1.1")
        .json(
            &json!({"ItemId":"movie-one", "PositionTicks":800_000_000, "PlaySessionId":"observed"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(observed.status(), StatusCode::NO_CONTENT);

    let (status, _, data) = request(&app, "GET", &path, Some(ADMIN), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(data["streams"], 1);
    assert_eq!(data["viewers"], 1);
    assert_eq!(data["source"], "upstream");
    let active = &data["items"][0];
    assert_eq!(active["username"], "Alice");
    assert_eq!(active["ip"], "1.1.1.1");
    assert_eq!(active["position_seconds"], 90);
    assert_eq!(active["duration_seconds"], 360);
    assert_eq!(active["method"], "DirectPlay");
    assert_eq!(active["poster_id"], "movie-one");
    let paused = &data["paused_items"][0];
    assert_eq!(paused["episode"], "S01E02");
    assert_eq!(paused["ip"], "fd12::1");
    assert_eq!(paused["region"], "内网");
    assert_eq!(paused["poster_id"], "example-series");
    assert!(paused["position_seconds"].is_null());

    let (status, headers, _) = request(&app, "GET", &poster, Some(ADMIN), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    for target in [path, poster] {
        assert_eq!(
            request(&app, "GET", &target, Some(&alice), Value::Null)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
    let history = request(&app, "GET", "/api/v1/watch", Some(ADMIN), Value::Null)
        .await
        .2;
    assert!(history["recent"][0].get("ip").is_none());
}

#[tokio::test]
async fn personal_analytics_and_regional_analytics_have_separate_access() {
    let dir = TempDir::create();
    let (app, port) = setup(&dir).await;
    let alice = login(&app, &port, "alice").await;
    let path = "/api/portal/watch/analytics?days=7";
    let public = request(&app, "GET", path, None, Value::Null).await;
    assert_eq!(public.0, StatusCode::UNAUTHORIZED);
    let own = request(&app, "GET", path, Some(&alice), Value::Null).await;
    assert_eq!(own.0, StatusCode::OK);
    assert_eq!(own.1[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(own.2["days"].as_array().unwrap().len(), 7);
    let location = "/api/v1/watch/geography?days=7";
    let denied = request(&app, "GET", location, Some(&alice), Value::Null).await;
    assert_eq!(denied.0, StatusCode::FORBIDDEN);
    let admin = request(&app, "GET", location, Some(ADMIN), Value::Null).await;
    assert_eq!(admin.0, StatusCode::OK);
    assert_eq!(admin.2["unlocated_sessions"], 0);
    assert_eq!(admin.2["countries"], json!([]));
}
