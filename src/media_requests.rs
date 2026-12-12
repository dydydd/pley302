use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use diesel::prelude::*;
use diesel::sql_types::BigInt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::admin::{Runtime, require_admin};
use crate::automation_store::{JobState, RequestTarget};
use crate::library::Library;
use crate::moviepilot::{ActiveDownload, DownloadProgress, Subscription};
use crate::portal::{ApiError, ApiResult, Session, require_session};
use crate::schema::{media_requests as rows, request_support as support};
use crate::tmdb::{self, MediaKind};
use crate::{portal_notices, watch};

const PAGE_SIZE: i64 = 30;

/// Persisted request states. SQLite and the HTTP API use the same labels.
#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum RequestStatus {
    Pending,
    Approved,
    Rejected,
    Fulfilled,
}

impl RequestStatus {
    const ACTIVE: [&'static str; 2] = [Self::Pending.as_str(), Self::Approved.as_str()];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Fulfilled => "fulfilled",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "rejected" => Some(Self::Rejected),
            "fulfilled" => Some(Self::Fulfilled),
            _ => None,
        }
    }

    fn notice(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Approved => Some(("求片已通过", "已通过审核")),
            Self::Fulfilled => Some(("求片已入库", "已完成入库")),
            Self::Rejected => Some(("求片未通过", "未通过审核")),
            Self::Pending => None,
        }
    }
}

impl TryFrom<String> for RequestStatus {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or("unknown request status")
    }
}

#[derive(Serialize, Queryable, Selectable)]
#[diesel(table_name = rows)]
struct MediaRequest {
    id: i64,
    server: String,
    username: String,
    #[diesel(deserialize_as = String)]
    kind: MediaKind,
    tmdb_id: i64,
    title: String,
    poster: String,
    #[diesel(deserialize_as = String)]
    status: RequestStatus,
    note: String,
    automation_status: String,
    automation_note: String,
    #[serde(skip_serializing)]
    automation_target: String,
    created_at: i64,
    updated_at: i64,
}

impl MediaRequest {
    fn downloads<'a>(&self, active: &'a [ActiveDownload]) -> Vec<&'a DownloadProgress> {
        if self.status != RequestStatus::Approved
            || self.automation_status != JobState::Submitted.value()
        {
            return Vec::new();
        }
        let season = if self.kind == MediaKind::Tv {
            let Ok(target) = serde_json::from_str::<RequestTarget>(&self.automation_target) else {
                return Vec::new();
            };
            Some(target.season)
        } else {
            None
        };
        let target = Subscription {
            kind: self.kind,
            tmdb_id: self.tmdb_id,
            season,
        };
        active
            .iter()
            .filter_map(|item| item.progress(target))
            .take(8)
            .collect()
    }
}

#[derive(Serialize)]
struct Page {
    items: Vec<Value>,
    total: i64,
    page: i64,
}

#[derive(Deserialize, Default)]
struct PageQuery {
    status: Option<String>,
    page: Option<i64>,
    sort: Option<String>,
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    Admin,
    Mine(&'a Session),
    Active(&'a Session),
}

impl Page {
    fn load(
        db: &Library,
        scope: Scope<'_>,
        query: &PageQuery,
        downloads: &[ActiveDownload],
    ) -> ApiResult<Self> {
        let status = query
            .status
            .as_deref()
            .filter(|status| !status.is_empty())
            .map(|status| {
                RequestStatus::parse(status)
                    .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "无效的求片状态"))
            })
            .transpose()?;
        let filter = || {
            let mut filter = rows::table.into_boxed();
            match scope {
                Scope::Mine(user) => {
                    filter = filter.filter(
                        rows::server
                            .eq(&user.server)
                            .and(rows::user_id.eq(&user.id))
                            .or(rows::id.eq_any(
                                support::table
                                    .filter(support::server.eq(&user.server))
                                    .filter(support::user_id.eq(&user.id))
                                    .select(support::request_id),
                            )),
                    );
                }
                Scope::Active(_) => {
                    filter = filter.filter(rows::status.eq_any(RequestStatus::ACTIVE))
                }
                Scope::Admin => {}
            }
            if let Some(status) = status {
                filter = filter.filter(rows::status.eq(status.as_str()));
            }
            filter
        };
        let page = query.page.unwrap_or(1).clamp(1, 1_000_000);
        let mut conn = db.lock().map_err(ApiError::storage)?;
        let total = filter()
            .count()
            .get_result(&mut *conn)
            .map_err(ApiError::storage)?;
        let count = || {
            diesel::dsl::sql::<BigInt>(
                "(SELECT COUNT(*) FROM request_support WHERE request_support.request_id = media_requests.id)",
            )
        };
        let mut query_rows = filter()
            .select((MediaRequest::as_select(), rows::user_id, count()))
            .offset((page - 1) * PAGE_SIZE)
            .limit(PAGE_SIZE);
        query_rows =
            if query.sort.as_deref() == Some("support") || matches!(scope, Scope::Active(_)) {
                query_rows.order((count().desc(), rows::created_at.desc(), rows::id.desc()))
            } else {
                query_rows.order((rows::created_at.desc(), rows::id.desc()))
            };
        let results = query_rows
            .load::<(MediaRequest, String, i64)>(&mut *conn)
            .map_err(ApiError::storage)?;
        let user = match scope {
            Scope::Mine(user) | Scope::Active(user) => Some(user),
            Scope::Admin => None,
        };
        let joined: Vec<i64> = if let Some(user) = user {
            support::table
                .filter(support::server.eq(&user.server))
                .filter(support::user_id.eq(&user.id))
                .filter(support::request_id.eq_any(results.iter().map(|(row, _, _)| row.id)))
                .select(support::request_id)
                .load(&mut *conn)
                .map_err(ApiError::storage)?
        } else {
            Vec::new()
        };
        let items = results.into_iter().map(|(row, user_id, count)| {
            let is_joined = joined.contains(&row.id);
            let is_own = user.is_some_and(|user| user.server == row.server && user.id == user_id);
            if matches!(scope, Scope::Active(_)) {
                json!({"id": row.id, "kind": row.kind, "tmdb_id": row.tmdb_id, "title": row.title,
                    "poster": row.poster, "status": row.status, "support_count": count,
                    "joined": is_joined, "own": is_own, "created_at": row.created_at})
            } else {
                let show_owner = is_own || matches!(scope, Scope::Admin);
                let progress = row.downloads(downloads);
                json!({ "id": row.id, "server": show_owner.then_some(row.server), "username": show_owner.then_some(row.username), "kind": row.kind,
                    "tmdb_id": row.tmdb_id, "title": row.title, "poster": row.poster, "status": row.status,
                    "note": row.note, "created_at": row.created_at, "updated_at": row.updated_at,
                    "automation_status": row.automation_status,
                    "automation_note": row.automation_note, "downloads": progress,
                    "support_count": count, "joined": is_joined, "own": is_own })
            }
        }).collect();
        Ok(Self { items, total, page })
    }
}

pub(crate) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/api/portal/catalog", get(catalog))
        .route("/api/portal/requests", get(user_list).post(create))
        .route("/api/portal/requests/active", get(active_list))
        .route("/api/portal/requests/{id}/support", post(join))
        .route("/api/v1/requests", get(admin_list))
        .route("/api/v1/requests/{id}", patch(update))
}

#[derive(PartialEq)]
enum CatalogTab {
    Trending,
    Movie,
    Tv,
    Search,
}

impl CatalogTab {
    fn from_query(value: Option<&str>) -> ApiResult<Self> {
        match value {
            None | Some("trending") => Ok(Self::Trending),
            Some("movie") => Ok(Self::Movie),
            Some("tv") => Ok(Self::Tv),
            Some("search") => Ok(Self::Search),
            _ => Err(ApiError::new(StatusCode::BAD_REQUEST, "无效的浏览分类")),
        }
    }

    fn feed(&self) -> (&'static str, Option<MediaKind>) {
        match self {
            Self::Trending => ("/trending/all/day", None),
            Self::Movie => ("/movie/popular", Some(MediaKind::Movie)),
            Self::Tv => ("/tv/popular", Some(MediaKind::Tv)),
            Self::Search => ("/search/multi", None),
        }
    }
}

#[derive(Deserialize)]
struct CatalogQuery {
    tab: Option<String>,
    q: Option<String>,
    page: Option<i32>,
}

async fn catalog(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<CatalogQuery>,
) -> ApiResult<Json<Value>> {
    require_session(&runtime, &headers)?;
    let page = query.page.unwrap_or(1).clamp(1, 500);
    let tab = CatalogTab::from_query(query.tab.as_deref())?;
    let (path, kind) = tab.feed();
    let mut params = vec![
        ("page", page.to_string()),
        ("include_adult", "false".into()),
    ];
    if tab == CatalogTab::Search {
        let q = query.q.as_deref().unwrap_or("").trim();
        if q.is_empty() || q.chars().count() > 120 {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "请填写 1 至 120 个字符的片名",
            ));
        }
        params.push(("query", q.into()));
    }
    let reply = runtime.tmdb().get(path, &params).await?;
    let items: Vec<_> = reply["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let kind = kind.or_else(|| MediaKind::parse(item["media_type"].as_str()?))?;
            tmdb::Media::from_tmdb(item, kind)
        })
        .collect();
    Ok(Json(json!({
        "items": items, "page": page, "pages": reply["total_pages"].as_i64().unwrap_or(1).clamp(1, 500)
    })))
}

async fn user_list(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> ApiResult<Json<Page>> {
    let session = require_session(&runtime, &headers)?;
    let downloads = runtime.media_sync.downloads(&runtime.config());
    Page::load(
        &runtime.library(),
        Scope::Mine(&session),
        &query,
        &downloads,
    )
    .map(Json)
}

async fn active_list(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> ApiResult<Json<Page>> {
    let user = require_session(&runtime, &headers)?;
    Page::load(&runtime.library(), Scope::Active(&user), &query, &[]).map(Json)
}

async fn admin_list(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> ApiResult<Json<Page>> {
    require_admin(&runtime, &headers).await?;
    Page::load(&runtime.library(), Scope::Admin, &query, &[]).map(Json)
}

#[derive(Deserialize)]
struct NewRequest {
    kind: String,
    tmdb_id: i64,
}

struct RequestMedia {
    kind: MediaKind,
    tmdb_id: i64,
}

impl NewRequest {
    fn validate(self) -> ApiResult<RequestMedia> {
        let kind = MediaKind::parse(&self.kind)
            .filter(|_| self.tmdb_id > 0)
            .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "求片条目无效"))?;
        Ok(RequestMedia {
            kind,
            tmdb_id: self.tmdb_id,
        })
    }
}

#[derive(Serialize)]
struct Created {
    #[serde(flatten)]
    request: MediaRequest,
    joined: bool,
}

impl Created {
    fn response(self) -> Json<Value> {
        let mut value = json!(self);
        if self.joined
            && let Some(fields) = value.as_object_mut()
        {
            fields.remove("server");
            fields.remove("username");
        }
        Json(value)
    }
}

impl MediaRequest {
    fn add_support(conn: &mut SqliteConnection, user: &Session, id: i64) -> QueryResult<()> {
        diesel::insert_into(support::table)
            .values((
                support::request_id.eq(id),
                support::server.eq(&user.server),
                support::user_id.eq(&user.id),
            ))
            .on_conflict_do_nothing()
            .execute(conn)?;
        Ok(())
    }
}

impl RequestMedia {
    fn find_or_join(
        &self,
        conn: &mut SqliteConnection,
        user: &Session,
    ) -> QueryResult<Option<Created>> {
        let matches_media = || {
            rows::table
                .filter(rows::kind.eq(self.kind.as_str()))
                .filter(rows::tmdb_id.eq(self.tmdb_id))
        };
        if let Some(request) = matches_media()
            .filter(rows::server.eq(&user.server))
            .filter(rows::user_id.eq(&user.id))
            .select(MediaRequest::as_select())
            .first(conn)
            .optional()?
        {
            return Ok(Some(Created {
                request,
                joined: false,
            }));
        }
        let active = matches_media()
            .filter(rows::status.eq_any(RequestStatus::ACTIVE))
            .order(rows::id.asc())
            .select(MediaRequest::as_select())
            .first(conn)
            .optional()?;
        if let Some(request) = active {
            MediaRequest::add_support(conn, user, request.id)?;
            Ok(Some(Created {
                request,
                joined: true,
            }))
        } else {
            Ok(None)
        }
    }
}

async fn create(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<NewRequest>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let input = input.validate()?;
    let db = runtime.library();
    {
        let mut conn = db.lock().map_err(ApiError::storage)?;
        if let Some(existing) = conn
            .immediate_transaction(|conn| input.find_or_join(conn, &user))
            .map_err(ApiError::storage)?
        {
            return Ok(existing.response());
        }
    }
    let reply = runtime
        .tmdb()
        .get(&format!("/{}/{}", input.kind, input.tmdb_id), &[])
        .await?;
    let media = tmdb::Media::from_tmdb(&reply, input.kind)
        .filter(|media| media.id == input.tmdb_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "TMDB 中找不到可请求的条目"))?;
    let mut conn = db.lock().map_err(ApiError::storage)?;
    conn.immediate_transaction(|conn| {
        if let Some(existing) = input.find_or_join(conn, &user)? {
            return Ok(existing);
        }
        let now = watch::now_ms();
        diesel::insert_into(rows::table)
            .values((
                rows::server.eq(&user.server),
                rows::user_id.eq(&user.id),
                rows::username.eq(&user.username),
                rows::kind.eq(media.kind.as_str()),
                rows::tmdb_id.eq(media.id),
                rows::title.eq(media.title),
                rows::poster.eq(media.poster),
                rows::status.eq(RequestStatus::Pending.as_str()),
                rows::note.eq(""),
                rows::created_at.eq(now),
                rows::updated_at.eq(now),
            ))
            .execute(conn)?;
        input
            .find_or_join(conn, &user)?
            .ok_or(diesel::result::Error::NotFound)
    })
    .map(Created::response)
    .map_err(ApiError::storage)
}

async fn join(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let db = runtime.library();
    let mut conn = db.lock().map_err(ApiError::storage)?;
    let exists = conn
        .immediate_transaction(|conn| {
            let active = rows::table
                .find(id)
                .filter(rows::status.eq_any(RequestStatus::ACTIVE))
                .select((rows::server, rows::user_id))
                .first::<(String, String)>(conn)
                .optional()?;
            let Some((server, user_id)) = active else {
                return Ok::<_, diesel::result::Error>(false);
            };
            if server != user.server || user_id != user.id {
                MediaRequest::add_support(conn, &user, id)?;
            }
            Ok(true)
        })
        .map_err(ApiError::storage)?;
    if exists {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::CONFLICT,
            "这个求片已结束，请刷新列表",
        ))
    }
}

#[derive(Deserialize)]
struct Update {
    status: String,
    note: String,
    updated_at: i64,
}

async fn update(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<Update>,
) -> ApiResult<Json<MediaRequest>> {
    require_admin(&runtime, &headers).await?;
    let status = RequestStatus::parse(&input.status)
        .filter(|_| input.note.chars().count() <= 500)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "请选择处理结果，处理说明最多 500 字",
            )
        })?;
    let _dispatch = runtime.media_sync.dispatch.lock().await;
    let db = runtime.library();
    let mut conn = db.lock().map_err(ApiError::storage)?;
    let current = conn
        .immediate_transaction(|conn| {
            let previous = rows::table
                .find(id)
                .filter(rows::updated_at.eq(input.updated_at))
                .select(MediaRequest::as_select())
                .first::<MediaRequest>(conn)?;
            let note = input.note.trim();
            diesel::update(rows::table.find(id))
                .set((
                    rows::status.eq(status.as_str()),
                    rows::note.eq(note),
                    rows::updated_at.eq(watch::now_ms().max(input.updated_at.saturating_add(1))),
                ))
                .execute(conn)?;
            if status == RequestStatus::Approved
                && (previous.status != status
                    || previous.automation_status.is_empty()
                    || previous.automation_status == JobState::Error.value())
            {
                diesel::update(rows::table.find(id))
                    .set((
                        rows::automation_status.eq(JobState::Queued.value()),
                        rows::automation_note.eq("等待自动处理"),
                        rows::automation_target.eq(""),
                        rows::automation_checked_at.eq(0),
                    ))
                    .execute(conn)?;
            } else if status != RequestStatus::Approved && previous.status != status {
                diesel::update(rows::table.find(id))
                    .set((
                        rows::automation_status.eq(""),
                        rows::automation_note.eq(""),
                        rows::automation_target.eq(""),
                        rows::automation_checked_at.eq(0),
                    ))
                    .execute(conn)?;
            }
            if previous.status != status
                && let Some((title, summary)) = status.notice()
            {
                let mut body = format!("「{}」{summary}。", previous.title);
                if !note.is_empty() {
                    body.push('\n');
                    body.push_str(note);
                }
                portal_notices::request_update(conn, id, title, &body)?;
            }
            rows::table
                .find(id)
                .select(MediaRequest::as_select())
                .first(conn)
        })
        .map_err(|err| match err {
            diesel::result::Error::NotFound => {
                ApiError::new(StatusCode::CONFLICT, "求片已更新，请刷新后再试")
            }
            err => ApiError::storage(err),
        })?;
    if status == RequestStatus::Approved {
        runtime.media_sync.wake();
    }
    tracing::info!(id, "updated media request");
    Ok(Json(current))
}
