//! Connect approved requests and missing episodes to MoviePilot and verify local inventory.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Datelike, Days, NaiveDate};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};
use tokio::time::{self, MissedTickBehavior};

use crate::admin::{Runtime, require_local_admin};
use crate::automation_store::{JobState, QueuedRequest, RequestTarget};
use crate::config::{Config, EmbyServer};
use crate::library::Library;
use crate::moviepilot::{ActiveDownload, MoviePilot, Subscription};
use crate::portal::{ApiError, ApiResult, require_session};
use crate::series_feed::{LibraryFeed, SeasonScope, SeriesPlan, today};
use crate::tmdb::{MediaKind, Tmdb};
use crate::watch;

const TICK_MS: i64 = 45_000;
const DOWNLOAD_INTERVAL: Duration = Duration::from_secs(10);
const DOWNLOAD_MAX_AGE: Duration = Duration::from_secs(35);
const HOUR_MS: i64 = 3_600_000;
const NO_EMBY_KEY: &str = "请在服务器配置中填写 Emby 管理 API Key";
const NO_MOVIEPILOT: &str = "请在设置中配置 MoviePilot 地址和 API Key";

#[derive(Default)]
pub(crate) struct Coordinator {
    pub dispatch: Mutex<()>,
    notify: Notify,
    force_scan: AtomicBool,
    downloads: RwLock<Option<DownloadSnapshot>>,
}

struct DownloadSnapshot {
    origin: String,
    fetched: Instant,
    rows: Arc<[ActiveDownload]>,
}

impl Coordinator {
    pub(crate) fn wake(&self) {
        self.notify.notify_one();
    }

    pub(crate) fn downloads(&self, config: &Config) -> Arc<[ActiveDownload]> {
        let Some(pilot) = MoviePilot::configured(&config.media_automation) else {
            return Arc::from([]);
        };
        self.downloads
            .read()
            .ok()
            .and_then(|entry| {
                let snapshot = entry.as_ref()?;
                (snapshot.origin == pilot.origin && snapshot.fetched.elapsed() <= DOWNLOAD_MAX_AGE)
                    .then(|| snapshot.rows.clone())
            })
            .unwrap_or_default()
    }

    async fn refresh_downloads(&self, pilot: &MoviePilot<'_>) {
        match pilot.downloads().await {
            Ok(rows) => {
                if let Ok(mut slot) = self.downloads.write() {
                    *slot = Some(DownloadSnapshot {
                        origin: pilot.origin.to_owned(),
                        fetched: Instant::now(),
                        rows: rows.into(),
                    });
                }
            }
            Err(err) => tracing::debug!(%err, "MoviePilot download progress"),
        }
    }

    fn scan(&self) {
        self.force_scan.store(true, Ordering::Release);
        self.wake();
    }
}

pub(crate) fn spawn(runtime: &Arc<Runtime>) {
    spawn_downloads(runtime);
    let runtime = Arc::downgrade(runtime);
    tokio::spawn(async move {
        let mut interval = time::interval(Duration::from_millis(TICK_MS as u64));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while let Some(runtime) = runtime.upgrade() {
            tokio::select! {
                _ = interval.tick() => {}
                _ = runtime.media_sync.notify.notified() => {}
            }
            let force = runtime.media_sync.force_scan.swap(false, Ordering::AcqRel);
            let config = runtime.config();
            let tmdb = runtime.tmdb();
            let mut servers = HashSet::new();
            for server in config.enabled() {
                let host = server.host.trim_end_matches('/');
                if servers.insert(host)
                    && let Err(err) = sync_server(&runtime, &config, server, &tmdb, force).await
                {
                    tracing::warn!(port = server.proxy_port, %err, "media automation sync");
                }
            }
        }
    });
}

fn spawn_downloads(runtime: &Arc<Runtime>) {
    let runtime = Arc::downgrade(runtime);
    tokio::spawn(async move {
        let mut interval = time::interval(DOWNLOAD_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let Some(runtime) = runtime.upgrade() else {
                break;
            };
            let config = runtime.config();
            if let Some(pilot) = MoviePilot::configured(&config.media_automation)
                && runtime.library().watches_downloads().unwrap_or(false)
            {
                runtime.media_sync.refresh_downloads(&pilot).await;
            }
        }
    });
}

async fn sync_server(
    runtime: &Runtime,
    config: &Config,
    server: &EmbyServer,
    tmdb: &Tmdb<'_>,
    force: bool,
) -> Result<(), String> {
    let db = runtime.library();
    let host = server.host.trim_end_matches('/');
    let token = runtime
        .management_key(server)
        .map_err(|_| "无法读取媒体服务器管理 API Key")?;
    let jobs = db.approved_jobs(host)?;
    if token.is_empty() {
        for job in jobs {
            db.note_automation(&job, JobState::Waiting, NO_EMBY_KEY, None, watch::now_ms())?;
        }
        return Ok(());
    }
    let emby = LibraryFeed::new(host, &token);
    let pilot = MoviePilot::configured(&config.media_automation);
    for job in jobs {
        let mut target = job.season_target();
        let result =
            process_request(runtime, &db, &job, &emby, tmdb, pilot.as_ref(), &mut target).await;
        let (state, message) = result.unwrap_or_else(|err| {
            tracing::warn!(id = job.id, %err, "media request sync");
            (
                JobState::Error,
                "自动处理暂时失败，将重试。可在服务日志查看原因".into(),
            )
        });
        db.note_automation(&job, state, &message, target.as_ref(), watch::now_ms())?;
    }
    scan_library(&db, host, &emby, tmdb, force).await?;
    verify_repairs(&db, host, &emby).await?;
    if let Some(pilot) = pilot {
        repair(
            &db,
            host,
            &emby,
            &pilot,
            config.media_automation.auto_repair,
        )
        .await?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum RequestProgress {
    Complete,
    WaitingForAirDate,
    NeedsDownload(Subscription),
}

async fn inspect_request(
    job: &QueuedRequest,
    emby: &LibraryFeed<'_>,
    tmdb: &Tmdb<'_>,
    target: &mut Option<RequestTarget>,
) -> Result<RequestProgress, &'static str> {
    let matches = emby.matching(job.kind, job.tmdb_id).await?;
    if job.kind == MediaKind::Movie {
        return Ok(if matches.is_empty() {
            RequestProgress::NeedsDownload(Subscription {
                kind: job.kind,
                tmdb_id: job.tmdb_id,
                season: None,
            })
        } else {
            RequestProgress::Complete
        });
    }
    if target.is_none() {
        let plan = SeriesPlan::load(tmdb, job.tmdb_id, SeasonScope::Recent).await?;
        *target = plan.seasons.into_iter().find_map(|season| {
            let episodes: Vec<i32> = season
                .episodes
                .into_iter()
                .filter(|episode| episode.date < today())
                .map(|episode| episode.number)
                .collect();
            (!episodes.is_empty()).then_some(RequestTarget {
                season: season.number,
                episodes,
            })
        });
    }
    let Some(season) = target else {
        return Ok(RequestProgress::WaitingForAirDate);
    };
    for series in matches {
        if let Some(id) = series["Id"].as_str() {
            let numbers = emby.episodes(id, season.season).await?;
            if season
                .episodes
                .iter()
                .all(|episode| numbers.contains(episode))
            {
                return Ok(RequestProgress::Complete);
            }
        }
    }
    Ok(RequestProgress::NeedsDownload(Subscription {
        kind: job.kind,
        tmdb_id: job.tmdb_id,
        season: Some(season.season),
    }))
}

async fn process_request(
    runtime: &Runtime,
    db: &Library,
    job: &QueuedRequest,
    emby: &LibraryFeed<'_>,
    tmdb: &Tmdb<'_>,
    pilot: Option<&MoviePilot<'_>>,
    target: &mut Option<RequestTarget>,
) -> Result<(JobState, String), String> {
    let subscription = match inspect_request(job, emby, tmdb, target).await? {
        RequestProgress::Complete => {
            return Ok((JobState::Fulfilled, "已通过 Emby 核实入库".into()));
        }
        RequestProgress::WaitingForAirDate => {
            return Ok((JobState::Waiting, "等待 TMDB 确认已播出集数".into()));
        }
        RequestProgress::NeedsDownload(subscription) => subscription,
    };
    let Some(pilot) = pilot else {
        return Ok((JobState::Waiting, NO_MOVIEPILOT.into()));
    };
    let _dispatch = runtime.media_sync.dispatch.lock().await;
    if !db.still_approved(job)? {
        return Ok((JobState::Waiting, String::new()));
    }
    let result = dispatch(db, pilot, subscription).await;
    Ok(match result {
        Ok(()) => (
            JobState::Submitted,
            "MoviePilot 已接单，等待 Emby 入库".into(),
        ),
        Err(err) => {
            tracing::warn!(id = job.id, %err, "MoviePilot request dispatch");
            (
                JobState::Error,
                "MoviePilot 接单或搜索失败，将重试。请检查连接和媒体匹配".into(),
            )
        }
    })
}

async fn dispatch(
    db: &Library,
    pilot: &MoviePilot<'_>,
    target: Subscription,
) -> Result<(), String> {
    let now = watch::now_ms();
    if db
        .recent_submission(pilot.origin, target, now - 24 * HOUR_MS)?
        .is_none()
    {
        let id = pilot.submit(target).await?;
        pilot.search(id).await?;
        db.save_submission(pilot.origin, target, id, now)?;
    }
    Ok(())
}

async fn scan_library(
    db: &Library,
    host: &str,
    emby: &LibraryFeed<'_>,
    tmdb: &Tmdb<'_>,
    force: bool,
) -> Result<(), String> {
    let now = watch::now_ms();
    let previous = db.scan_progress(host)?;
    if !force
        && previous
            .as_ref()
            .is_some_and(|progress| progress.next_at > now)
    {
        return Ok(());
    }
    let offset = previous.as_ref().map_or(0, |progress| progress.next_offset);
    let last = previous.as_ref().map_or(0, |progress| progress.last_scan);
    if !tmdb.is_configured() {
        return db.save_scan(host, offset, now + HOUR_MS, last, "请先配置 TMDB 密钥");
    }
    let page = match emby.ongoing(offset).await {
        Ok(page) => page,
        Err(err) => return db.save_scan(host, offset, now + 5 * TICK_MS, last, err),
    };
    let mut results = stream::iter(page.shows.into_iter().map(|show| async move {
        let plan = SeriesPlan::load(tmdb, show.tmdb_id, SeasonScope::OngoingSeries).await?;
        for season in plan.seasons {
            let episodes = emby.episodes(&show.id, season.number).await?;
            db.save_episodes(host, &show, &season, &episodes, now)?;
        }
        Ok::<_, String>(())
    }))
    .buffer_unordered(4);
    let mut error = None;
    while let Some(result) = results.next().await {
        if let Err(err) = result {
            error = Some(err);
        }
    }
    let next = page.next.unwrap_or(0);
    let wait = if next != 0 {
        TICK_MS
    } else if error.is_some() {
        HOUR_MS
    } else {
        6 * HOUR_MS
    };
    let last = if next == 0 && error.is_none() {
        now
    } else {
        last
    };
    db.save_scan(host, next, now + wait, last, error.as_deref().unwrap_or(""))
}

async fn verify_repairs(db: &Library, host: &str, emby: &LibraryFeed<'_>) -> Result<(), String> {
    for repair in db.submitted_repairs(host)? {
        match emby.episodes(&repair.series_id, repair.season).await {
            Ok(episodes) => db.confirm_repair(host, &repair, &episodes, watch::now_ms())?,
            Err(err) => {
                tracing::warn!(tmdb_id = repair.tmdb_id, %err, "episode inventory check");
                db.confirm_repair(host, &repair, &HashSet::new(), watch::now_ms())?;
            }
        }
    }
    Ok(())
}

async fn repair(
    db: &Library,
    host: &str,
    emby: &LibraryFeed<'_>,
    pilot: &MoviePilot<'_>,
    automatic: bool,
) -> Result<(), String> {
    let date = today();
    for target in db.repair_targets(host, date, automatic, watch::now_ms() - 24 * HOUR_MS)? {
        let numbers = match emby.episodes(&target.series_id, target.season).await {
            Ok(numbers) => numbers,
            Err(err) => {
                tracing::warn!(tmdb_id = target.tmdb_id, %err, "episode inventory check before dispatch");
                continue;
            }
        };
        db.confirm_repair(host, &target, &numbers, watch::now_ms())?;
        if !db.has_missing_episodes(host, &target, date)? {
            continue;
        }
        let submission = Subscription {
            kind: MediaKind::Tv,
            tmdb_id: target.tmdb_id,
            season: Some(target.season),
        };
        let state = match dispatch(db, pilot, submission).await {
            Ok(()) => JobState::Submitted,
            Err(err) => {
                tracing::warn!(tmdb_id = target.tmdb_id, season = target.season, %err, "MoviePilot episode dispatch");
                JobState::Error
            }
        };
        db.mark_repair(host, (target.tmdb_id, target.season), date, state)?;
    }
    Ok(())
}

pub(crate) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/api/v1/media-automation/servers", get(servers))
        .route("/api/v1/media-automation/check", post(check))
        .route("/api/v1/media-automation/scan", post(scan))
        .route("/api/v1/media-automation/missing/{port}", get(missing))
        .route(
            "/api/v1/media-automation/repair/{port}/{tmdb}/{season}",
            post(queue),
        )
        .route("/api/portal/calendar", get(calendar))
}

async fn servers(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    let db = runtime.library();
    let mut items = Vec::new();
    for server in config.enabled() {
        let scan = db
            .scan_progress(server.host.trim_end_matches('/'))
            .map_err(ApiError::storage)?;
        items.push(json!({
            "port": server.proxy_port, "name": server.name,
            "management_key_set": !runtime.management_key(server)?.is_empty(), "scan": scan
        }));
    }
    Ok(Json(json!({
        "items": items, "tmdb_configured": runtime.tmdb().is_configured(),
        "moviepilot_configured": MoviePilot::configured(&config.media_automation).is_some(),
        "auto_repair": config.media_automation.auto_repair
    })))
}

async fn check(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    MoviePilot::configured(&config.media_automation)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, NO_MOVIEPILOT))?
        .check()
        .await
        .map_err(|err| ApiError::new(StatusCode::BAD_GATEWAY, err))?;
    Ok(Json(json!({"ok": true})))
}

async fn scan(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    runtime.media_sync.scan();
    Ok(Json(json!({"queued": true})))
}

fn server_for_port(config: &Config, port: u16) -> ApiResult<&EmbyServer> {
    config
        .enabled()
        .find(|server| server.proxy_port == port)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到启用中的媒体服务器"))
}

#[derive(Deserialize)]
struct MissingQuery {
    page: Option<i64>,
    resolved: Option<bool>,
}

async fn missing(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(port): Path<u16>,
    Query(query): Query<MissingQuery>,
) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    let host = server_for_port(&config, port)?.host.trim_end_matches('/');
    let page = query.page.unwrap_or(1).clamp(1, 10000);
    let (total, items) = runtime
        .library()
        .missing_page(host, today(), page, query.resolved.unwrap_or(false))
        .map_err(ApiError::storage)?;
    Ok(Json(json!({"items": items, "total": total, "page": page})))
}

async fn queue(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path((port, tmdb, season)): Path<(u16, i64, i32)>,
) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    let server = server_for_port(&config, port)?;
    if runtime.management_key(server)?.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, NO_EMBY_KEY));
    }
    if MoviePilot::configured(&config.media_automation).is_none() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, NO_MOVIEPILOT));
    }
    let changed = runtime
        .library()
        .mark_repair(
            server.host.trim_end_matches('/'),
            (tmdb, season),
            today(),
            JobState::Queued,
        )
        .map_err(ApiError::storage)?;
    if changed == 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "本季没有可以提交的缺集",
        ));
    }
    runtime.media_sync.wake();
    Ok(Json(json!({"queued": changed})))
}

#[derive(Deserialize)]
struct CalendarQuery {
    start: Option<NaiveDate>,
}

async fn calendar(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<CalendarQuery>,
) -> ApiResult<impl IntoResponse> {
    let user = require_session(&runtime, &headers)?;
    let date = today();
    let start = query.start.unwrap_or(date);
    let (start, end) = start
        .checked_sub_days(Days::new(u64::from(start.weekday().num_days_from_monday())))
        .and_then(|start| start.checked_add_days(Days::new(7)).map(|end| (start, end)))
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "日期超出范围"))?;
    let config = runtime.config();
    let server = config
        .enabled()
        .find(|server| server.host.trim_end_matches('/') == user.server);
    let db = runtime.library();
    let mut items = Vec::new();
    let mut configured = false;
    if let Some(server) = server.filter(|_| !user.media_token().is_empty()) {
        configured = runtime.tmdb().is_configured() && !runtime.management_key(server)?.is_empty();
        let rows = db
            .favorite_calendar(&user.server, &user.id, start, end)
            .map_err(ApiError::storage)?;
        if !rows.is_empty() {
            let ids = rows
                .iter()
                .map(|row| row.episode.series_id.as_str())
                .collect();
            let allowed = LibraryFeed::new(&user.server, user.media_token())
                .visible_series(&user.id, &ids)
                .await
                .map_err(|_| {
                    ApiError::new(StatusCode::BAD_GATEWAY, "暂时无法读取你的媒体库权限")
                })?;
            items.extend(
                rows.into_iter()
                    .filter(|row| allowed.contains(&row.episode.series_id)),
            );
        }
    }
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(
            json!({"start": start.to_string(), "end": end.to_string(), "today": date.to_string(),
        "configured": configured, "items": items}),
        ),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use axum::body::{Body, to_bytes};
    use axum::extract::Request;
    use axum::http::header;
    use axum::response::{IntoResponse, Response};
    use axum::routing::any;
    use diesel::RunQueryDsl;
    use diesel::sql_types::Text;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use super::*;
    use crate::admin;

    const ADMIN: &str = "automation-test-admin";

    #[derive(Default)]
    struct Upstream {
        added: AtomicUsize,
        searched: AtomicUsize,
        imported: AtomicBool,
    }

    async fn upstream(State(state): State<Arc<Upstream>>, request: Request) -> Response {
        let path = request.uri().path();
        let imported = state.imported.load(Ordering::Relaxed);
        let day = today();
        let series = json!({"Id":"active-series","Type":"Series","Name":"Fixture series","ProviderIds":{"Tmdb":"42"}});
        let payload = match path {
            "/api/v1/subscribe/list" => {
                assert_eq!(request.headers()["X-API-KEY"], "pilot-test");
                json!({"success":true,"data":[]})
            }
            "/api/v1/download/" => {
                assert_eq!(request.headers()["X-API-KEY"], "pilot-test");
                json!({"success":true, "data":[
                    {"media":{"media_source":"themoviedb","media_id":"19","type":"电影"},
                     "progress":63.5,"state":"downloading","size":4096,"dlspeed":"12 MB","upspeed":"300 KB/s",
                     "left_time":"00:02:15","hash":"private","save_path":"/private/movie","trackers":["https://private"]},
                    {"media":{"media_source":"themoviedb","media_id":"999","type":"电影"},
                     "progress":35.0,"state":"downloading","size":4096},
                    {"media":{"media_source":"douban","media_id":"19","type":"电影"},
                     "progress":15.0,"state":"downloading","size":4096}
                ]})
            }
            "/api/v1/subscribe/" => {
                assert_eq!(request.method(), "POST");
                assert_eq!(request.headers()["X-API-KEY"], "pilot-test");
                let body = to_bytes(request.into_body(), 2048).await.unwrap();
                let data: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(data["media_source"], "themoviedb");
                match data["media_id"].as_str() {
                    Some("19") => assert_eq!(data["type"], "电影"),
                    Some("42") => {
                        assert_eq!(data["type"], "电视剧");
                        assert_eq!(data["season"], 2);
                    }
                    _ => panic!("unexpected subscription"),
                }
                let id = state.added.fetch_add(1, Ordering::Relaxed) + 1;
                json!({"success":true,"data":{"id":id}})
            }
            "/api/v1/subscribe/search/1" | "/api/v1/subscribe/search/2" => {
                assert_eq!(request.method(), "POST");
                assert_eq!(request.headers()["X-API-KEY"], "pilot-test");
                state.searched.fetch_add(1, Ordering::Relaxed);
                json!({"success":true})
            }
            "/tv/42" => json!({"in_production":true,"last_episode_to_air":{"season_number":2},
                "seasons":[{"season_number":1},{"season_number":2}]}),
            "/tv/42/season/1" => json!({"episodes":[{
                "episode_number":1,"air_date":(day - Days::new(365)).to_string(),"name":"First"
            }]}),
            "/tv/42/season/2" => json!({"episodes":[
                {"episode_number":1,"air_date":(day - Days::new(2)).to_string(),"name":"Available"},
                {"episode_number":2,"air_date":(day - Days::new(1)).to_string(),"name":"Missing"},
                {"episode_number":3,"air_date":day.to_string(),"name":"Today"},
                {"episode_number":4,"air_date":(day + Days::new(1)).to_string(),"name":"Upcoming"}
            ]}),
            "/Items" => {
                assert_eq!(request.headers()["X-Emby-Token"], "emby-test");
                let query = request.uri().query().unwrap_or_default();
                if query.contains("SeriesStatus=Continuing") {
                    json!({"Items":[series],"TotalRecordCount":1})
                } else if query.contains("Tmdb.19") {
                    let movie = json!({"Id":"movie","Name":"Fixture movie","Type":"Movie","ProviderIds":{"Tmdb":"19"},
                        "LocationType": if imported { "FileSystem" } else { "Virtual" } });
                    json!({"Items":[movie],"TotalRecordCount":1})
                } else {
                    json!({"Items":[],"TotalRecordCount":0})
                }
            }
            "/Shows/active-series/Episodes" => {
                assert_eq!(request.headers()["X-Emby-Token"], "emby-test");
                let query = request.uri().query().unwrap_or_default();
                let season = if query.contains("Season=1") { 1 } else { 2 };
                let mut items = vec![json!({"IndexNumber":1,"ParentIndexNumber":season})];
                if season == 2 {
                    items.push(if imported {
                        json!({"IndexNumber":2,"ParentIndexNumber":2})
                    } else {
                        json!({"IndexNumber":2,"ParentIndexNumber":2,"IsPlaceHolder":true})
                    });
                }
                json!({"Items":items,"TotalRecordCount":items.len()})
            }
            "/Users/AuthenticateByName" => {
                let bytes = to_bytes(request.into_body(), 2048).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                let user = body["Username"].as_str().unwrap();
                json!({"User":{"Id":user,"Name":user},"AccessToken":user})
            }
            "/Users/alice/Items" => {
                assert_eq!(request.headers()["X-Emby-Token"], "alice");
                json!({"Items":[series]})
            }
            "/Users/bob/Items" => {
                assert_eq!(request.headers()["X-Emby-Token"], "bob");
                json!({"Items":[]})
            }
            _ => return StatusCode::NOT_FOUND.into_response(),
        };
        Json(payload).into_response()
    }

    async fn call(
        app: &Router,
        method: &str,
        path: &str,
        auth: &str,
        body: Value,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut request = Request::builder().method(method).uri(path);
        if auth == ADMIN {
            request = request.header(header::AUTHORIZATION, format!("Bearer {auth}"));
        } else if !auth.is_empty() {
            request = request.header(header::COOKIE, auth);
        }
        let body = if body.is_null() {
            Body::empty()
        } else {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        };
        let (parts, body) = app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap()
            .into_parts();
        let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
        let data = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (parts.status, parts.headers, data)
    }

    #[tokio::test]
    async fn approved_downloads_and_missing_episodes_close_only_after_emby_import() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Upstream::default());
        let router = Router::new()
            .fallback(any(upstream))
            .with_state(state.clone());
        let task = tokio::spawn(axum::serve(listener, router).into_future());
        let mut config = Config::default();
        config.server.file_id_cache_file = ":memory:".into();
        config.server.admin_token = ADMIN.into();
        config.tmdb_token = "mock".into();
        config.media_automation.moviepilot_url = host.clone();
        config.media_automation.moviepilot_key = "pilot-test".into();
        config.emby_servers.push(EmbyServer {
            host: host.clone(),
            management_api_key: Some("emby-test".into()),
            ..EmbyServer::default()
        });
        let runtime = Runtime::new(Default::default(), config.clone()).unwrap();
        let tmdb = runtime.tmdb().with_origin(&host);
        let db = runtime.library();
        let app = admin::app(runtime.clone());
        diesel::sql_query(
            "INSERT INTO media_requests (id,server,user_id,username,kind,tmdb_id,title,poster,status,note,created_at,updated_at)
             VALUES (1,?1,'alice','alice','movie',19,'Fixture movie','','pending','',1,1),
                    (2,?1,'alice','alice','movie',20,'Old approval','','approved','',2,2)"
        ).bind::<Text,_>(&host).execute(&mut *db.lock().unwrap()).unwrap();

        let server = &config.emby_servers[0];
        let port = server.proxy_port;
        let missing = format!("/api/v1/media-automation/missing/{port}");
        let repair = format!("/api/v1/media-automation/repair/{port}/42/2");
        sync_server(&runtime, &config, server, &tmdb, true)
            .await
            .unwrap();
        assert_eq!(state.added.load(Ordering::Relaxed), 0);
        let data = call(&app, "GET", &missing, ADMIN, Value::Null).await.2;
        assert_eq!(data["total"], 1);
        assert_eq!(data["items"][0]["episode"], 2);
        assert_eq!(
            call(
                &app,
                "POST",
                "/api/v1/media-automation/check",
                ADMIN,
                Value::Null
            )
            .await
            .0,
            StatusCode::OK
        );

        let approval = call(
            &app,
            "PATCH",
            "/api/v1/requests/1",
            ADMIN,
            json!({"status":"approved","note":"","updated_at":1}),
        )
        .await;
        assert_eq!(approval.2["automation_status"], "queued");
        assert_eq!(
            call(&app, "POST", &repair, ADMIN, Value::Null).await.2["queued"],
            1
        );
        for _ in 0..2 {
            sync_server(&runtime, &config, server, &tmdb, false)
                .await
                .unwrap();
        }
        assert_eq!(state.added.load(Ordering::Relaxed), 2);
        assert_eq!(state.searched.load(Ordering::Relaxed), 2);
        let queue = call(&app, "GET", "/api/v1/requests", ADMIN, Value::Null)
            .await
            .2;
        assert_eq!(queue["items"][1]["status"], "approved");
        assert_eq!(queue["items"][1]["automation_status"], "submitted");
        let data = call(&app, "GET", &missing, ADMIN, Value::Null).await.2;
        assert_eq!(data["items"][0]["repair_state"], "submitted");

        let login = call(
            &app,
            "POST",
            "/api/portal/login",
            "",
            json!({"server":port,"username":"alice","password":"test"}),
        )
        .await;
        let alice = login.1[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let joined = call(
            &app,
            "POST",
            "/api/portal/login",
            "",
            json!({"server":port,"username":"supporter","password":"test"}),
        )
        .await;
        let supporter = joined.1[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        call(
            &app,
            "POST",
            "/api/portal/requests/1/support",
            supporter,
            Value::Null,
        )
        .await;
        let pilot = MoviePilot::configured(&config.media_automation).unwrap();
        assert!(db.watches_downloads().unwrap());
        runtime.media_sync.refresh_downloads(&pilot).await;
        for who in [alice, supporter] {
            let personal = call(&app, "GET", "/api/portal/requests", who, Value::Null)
                .await
                .2;
            let requested = personal["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == 1)
                .unwrap();
            assert_eq!(requested["downloads"].as_array().unwrap().len(), 1);
            let progress = &requested["downloads"][0];
            assert_eq!(progress["percent"], 63.5);
            assert_eq!(progress["state"], "downloading");
            assert_eq!(progress["download_speed"], "12 MB");
            assert!(
                progress.get("hash").is_none()
                    && progress.get("save_path").is_none()
                    && progress.get("trackers").is_none()
            );
            let active = call(&app, "GET", "/api/portal/requests/active", who, Value::Null)
                .await
                .2;
            assert!(active["items"][0].get("downloads").is_none());
        }

        state.imported.store(true, Ordering::Relaxed);
        for _ in 0..2 {
            sync_server(&runtime, &config, server, &tmdb, false)
                .await
                .unwrap();
        }
        let queue = call(&app, "GET", "/api/v1/requests", ADMIN, Value::Null)
            .await
            .2;
        assert_eq!(queue["items"][1]["status"], "fulfilled");
        let personal = call(&app, "GET", "/api/portal/requests", alice, Value::Null)
            .await
            .2;
        assert_eq!(personal["items"][1]["downloads"], json!([]));
        assert!(!db.watches_downloads().unwrap());
        let data = call(
            &app,
            "GET",
            &format!("{missing}?resolved=true"),
            ADMIN,
            Value::Null,
        )
        .await
        .2;
        assert_eq!(data["total"], 1);
        assert_eq!(data["items"][0]["repair_state"], "fulfilled");

        let calendar_path = "/api/portal/calendar";
        let before = call(&app, "GET", calendar_path, alice, Value::Null).await;
        assert_eq!(before.0, StatusCode::OK);
        assert_eq!(before.1[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(before.2["items"], json!([]));

        diesel::sql_query(
            r#"INSERT INTO portal_favorites (server,user_id,media_key,kind,media,created_at) VALUES
             (?1,'alice','tv:42','tv','{"poster":"https://image.tmdb.org/t/p/w342/example.jpg"}',1),
             (?1,'alice','library:active-series','tv','{}',2),
             (?1,'bob','tv:42','tv','{}',3),
             ('https://another.invalid','supporter','tv:42','tv','{}',4)"#,
        )
        .bind::<Text, _>(&host)
        .execute(&mut *db.lock().unwrap())
        .unwrap();
        let saved = call(&app, "GET", calendar_path, alice, Value::Null).await.2;
        let episodes = saved["items"].as_array().unwrap();
        let day = today();
        let expected = [
            day - Days::new(2),
            day - Days::new(1),
            day,
            day + Days::new(1),
        ]
        .into_iter()
        .filter(|dated| dated.iso_week() == day.iso_week())
        .count();
        assert_eq!(episodes.len(), expected);
        assert_eq!(
            episodes[0]["poster"],
            "/api/portal/library/active-series/poster"
        );
        assert_eq!(
            episodes[0]["fallback_poster"],
            "https://image.tmdb.org/t/p/w342/example.jpg"
        );
        let other = call(&app, "GET", calendar_path, supporter, Value::Null)
            .await
            .2;
        assert_eq!(other["items"], json!([]));
        let login = call(
            &app,
            "POST",
            "/api/portal/login",
            "",
            json!({"server":port,"username":"bob","password":"test"}),
        )
        .await;
        assert_eq!(login.0, StatusCode::OK);
        let bob = login.1[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let restricted = call(&app, "GET", calendar_path, bob, Value::Null).await.2;
        assert_eq!(restricted["items"], json!([]));

        assert_eq!(
            call(
                &app,
                "DELETE",
                "/api/portal/favorites/tv%3A42",
                alice,
                Value::Null
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        let legacy = call(&app, "GET", calendar_path, alice, Value::Null).await.2;
        assert_eq!(legacy["items"].as_array().unwrap().len(), expected);
        assert_eq!(
            call(
                &app,
                "DELETE",
                "/api/portal/favorites/library%3Aactive-series",
                alice,
                Value::Null
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "GET", calendar_path, alice, Value::Null).await.2["items"],
            json!([])
        );
        assert_eq!(
            call(&app, "GET", &missing, alice, Value::Null).await.0,
            StatusCode::FORBIDDEN
        );
        let inbox = call(&app, "GET", "/api/portal/notices", alice, Value::Null)
            .await
            .2;
        assert_eq!(
            inbox["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|notice| notice["title"] == "求片已入库")
                .count(),
            1
        );
        task.abort();
    }
}
