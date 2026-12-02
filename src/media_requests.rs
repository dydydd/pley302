use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, patch};
use axum::{Json, Router};
use diesel::prelude::*;
use diesel::sql_types::BigInt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::admin::{Runtime, require_admin};
use crate::library::Library;
use crate::portal::{ApiResult, Session, fail, require_session, storage_error};
use crate::schema::{media_requests as rows, request_support as support};
use crate::{portal_notices, tmdb, watch};

const PAGE_SIZE: i64 = 30;

#[derive(Serialize, Queryable, Selectable)]
#[diesel(table_name = rows)]
struct MediaRequest {
    id: i64,
    server: String,
    username: String,
    kind: String,
    tmdb_id: i64,
    title: String,
    poster: String,
    status: String,
    note: String,
    created_at: i64,
    updated_at: i64,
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

fn list(db: &Library, scope: Scope<'_>, query: &PageQuery) -> ApiResult<Page> {
    let status = query.status.as_deref().filter(|status| !status.is_empty());
    if status.is_some_and(|status| !valid_status(status)) {
        return Err(fail(StatusCode::BAD_REQUEST, "无效的求片状态"));
    }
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
                filter = filter.filter(rows::status.eq_any(["pending", "approved"]))
            }
            Scope::Admin => {}
        }
        if let Some(status) = status {
            filter = filter.filter(rows::status.eq(status));
        }
        filter
    };
    let page = query.page.unwrap_or(1).clamp(1, 1_000_000);
    let mut conn = db.lock().map_err(storage_error)?;
    let total = filter().count().get_result(&mut *conn).map_err(db_error)?;
    let count = || {
        diesel::dsl::sql::<BigInt>(
            "(SELECT COUNT(*) FROM request_support WHERE request_support.request_id = media_requests.id)",
        )
    };
    let mut query_rows = filter()
        .select((MediaRequest::as_select(), rows::user_id, count()))
        .offset((page - 1) * PAGE_SIZE)
        .limit(PAGE_SIZE);
    query_rows = if query.sort.as_deref() == Some("support") || matches!(scope, Scope::Active(_)) {
        query_rows.order((count().desc(), rows::created_at.desc(), rows::id.desc()))
    } else {
        query_rows.order((rows::created_at.desc(), rows::id.desc()))
    };
    let results = query_rows
        .load::<(MediaRequest, String, i64)>(&mut *conn)
        .map_err(db_error)?;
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
            .map_err(db_error)?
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
            json!({ "id": row.id, "server": show_owner.then_some(row.server), "username": show_owner.then_some(row.username), "kind": row.kind,
                "tmdb_id": row.tmdb_id, "title": row.title, "poster": row.poster, "status": row.status,
                "note": row.note, "created_at": row.created_at, "updated_at": row.updated_at,
                "support_count": count, "joined": is_joined, "own": is_own })
        }
    }).collect();
    Ok(Page { items, total, page })
}

fn db_error(err: diesel::result::Error) -> crate::portal::ApiError {
    storage_error(err.to_string())
}

fn valid_status(status: &str) -> bool {
    matches!(status, "pending" | "approved" | "rejected" | "fulfilled")
}

pub(crate) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/api/portal/catalog", get(catalog))
        .route("/api/portal/requests", get(user_list).post(create))
        .route("/api/portal/requests/active", get(active_list))
        .route(
            "/api/portal/requests/{id}/support",
            axum::routing::post(join),
        )
        .route("/api/v1/requests", get(admin_list))
        .route("/api/v1/requests/{id}", patch(update))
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
    let tab = query.tab.as_deref().unwrap_or("trending");
    let (path, kind) = match tab {
        "trending" => ("/trending/all/day", None),
        "movie" => ("/movie/popular", Some("movie")),
        "tv" => ("/tv/popular", Some("tv")),
        "search" => ("/search/multi", None),
        _ => return Err(fail(StatusCode::BAD_REQUEST, "无效的浏览分类")),
    };
    let mut params = vec![
        ("page", page.to_string()),
        ("include_adult", "false".into()),
    ];
    if tab == "search" {
        let q = query.q.as_deref().unwrap_or("").trim();
        if q.is_empty() || q.chars().count() > 120 {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "请填写 1 至 120 个字符的片名",
            ));
        }
        params.push(("query", q.into()));
    }
    let reply = tmdb::get(&runtime, path, &params).await?;
    let items: Vec<_> = reply["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            tmdb::media(
                item,
                kind.or_else(|| item["media_type"].as_str()).unwrap_or(""),
            )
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
    list(&runtime.library(), Scope::Mine(&session), &query).map(Json)
}

async fn active_list(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> ApiResult<Json<Page>> {
    let user = require_session(&runtime, &headers)?;
    list(&runtime.library(), Scope::Active(&user), &query).map(Json)
}

async fn admin_list(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> ApiResult<Json<Page>> {
    require_admin(&runtime, &headers)?;
    list(&runtime.library(), Scope::Admin, &query).map(Json)
}

#[derive(Deserialize)]
struct NewRequest {
    kind: String,
    tmdb_id: i64,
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

fn find_or_join(
    conn: &mut SqliteConnection,
    user: &Session,
    input: &NewRequest,
) -> QueryResult<Option<Created>> {
    let matches_media = || {
        rows::table
            .filter(rows::kind.eq(&input.kind))
            .filter(rows::tmdb_id.eq(input.tmdb_id))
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
        .filter(rows::status.eq_any(["pending", "approved"]))
        .order(rows::id.asc())
        .select(MediaRequest::as_select())
        .first(conn)
        .optional()?;
    if let Some(request) = active {
        add_support(conn, user, request.id)?;
        Ok(Some(Created {
            request,
            joined: true,
        }))
    } else {
        Ok(None)
    }
}

async fn create(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<NewRequest>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    if !matches!(input.kind.as_str(), "movie" | "tv") || input.tmdb_id <= 0 {
        return Err(fail(StatusCode::BAD_REQUEST, "求片条目无效"));
    }
    let db = runtime.library();
    {
        let mut conn = db.lock().map_err(storage_error)?;
        if let Some(existing) = conn
            .immediate_transaction(|conn| find_or_join(conn, &user, &input))
            .map_err(db_error)?
        {
            return Ok(existing.response());
        }
    }
    let reply = tmdb::get(&runtime, &format!("/{}/{}", input.kind, input.tmdb_id), &[]).await?;
    let media = tmdb::media(&reply, &input.kind)
        .filter(|media| media.id == input.tmdb_id)
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "TMDB 中找不到可请求的条目"))?;
    let mut conn = db.lock().map_err(storage_error)?;
    conn.immediate_transaction(|conn| {
        if let Some(existing) = find_or_join(conn, &user, &input)? {
            return Ok(existing);
        }
        let now = watch::now_ms();
        diesel::insert_into(rows::table)
            .values((
                rows::server.eq(&user.server),
                rows::user_id.eq(&user.id),
                rows::username.eq(&user.username),
                rows::kind.eq(&media.kind),
                rows::tmdb_id.eq(media.id),
                rows::title.eq(media.title),
                rows::poster.eq(media.poster),
                rows::status.eq("pending"),
                rows::note.eq(""),
                rows::created_at.eq(now),
                rows::updated_at.eq(now),
            ))
            .execute(conn)?;
        find_or_join(conn, &user, &input)?.ok_or(diesel::result::Error::NotFound)
    })
    .map(Created::response)
    .map_err(db_error)
}

async fn join(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
    let exists = conn
        .immediate_transaction(|conn| {
            let active = rows::table
                .find(id)
                .filter(rows::status.eq_any(["pending", "approved"]))
                .select((rows::server, rows::user_id))
                .first::<(String, String)>(conn)
                .optional()?;
            let Some((server, user_id)) = active else {
                return Ok::<_, diesel::result::Error>(false);
            };
            if server != user.server || user_id != user.id {
                add_support(conn, &user, id)?;
            }
            Ok(true)
        })
        .map_err(db_error)?;
    if exists {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(fail(StatusCode::CONFLICT, "这个求片已结束，请刷新列表"))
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
    require_admin(&runtime, &headers)?;
    if !valid_status(&input.status) || input.note.chars().count() > 500 {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "请选择处理结果，处理说明最多 500 字",
        ));
    }
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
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
                    rows::status.eq(&input.status),
                    rows::note.eq(note),
                    rows::updated_at.eq(watch::now_ms().max(input.updated_at.saturating_add(1))),
                ))
                .execute(conn)?;
            if previous.status != input.status {
                let progress = match input.status.as_str() {
                    "approved" => Some(("求片已通过", "已通过审核")),
                    "fulfilled" => Some(("求片已入库", "已完成入库")),
                    "rejected" => Some(("求片未通过", "未通过审核")),
                    _ => None,
                };
                if let Some((title, summary)) = progress {
                    let mut body = format!("「{}」{summary}。", previous.title);
                    if !note.is_empty() {
                        body.push('\n');
                        body.push_str(note);
                    }
                    portal_notices::request_update(conn, id, title, &body)?;
                }
            }
            rows::table
                .find(id)
                .select(MediaRequest::as_select())
                .first(conn)
        })
        .map_err(|error| match error {
            diesel::result::Error::NotFound => {
                fail(StatusCode::CONFLICT, "求片已更新，请刷新后再试")
            }
            error => db_error(error),
        })?;
    tracing::info!("updated media request {id}");
    Ok(Json(current))
}
