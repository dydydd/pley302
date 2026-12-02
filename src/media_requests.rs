use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, patch};
use axum::{Json, Router};
use diesel::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::admin::{Runtime, require_admin};
use crate::library::Library;
use crate::portal::{ApiResult, fail, require_session, storage_error};
use crate::schema::media_requests as rows;
use crate::{tmdb, watch};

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
    items: Vec<MediaRequest>,
    total: i64,
    page: i64,
}

#[derive(Deserialize, Default)]
struct PageQuery {
    status: Option<String>,
    page: Option<i64>,
}

fn list(db: &Library, owner: Option<(&str, &str)>, query: &PageQuery) -> ApiResult<Page> {
    let status = query.status.as_deref().filter(|status| !status.is_empty());
    if status.is_some_and(|status| !valid_status(status)) {
        return Err(fail(StatusCode::BAD_REQUEST, "无效的求片状态"));
    }
    let filter = || {
        let mut query = rows::table.into_boxed();
        if let Some((server, user)) = owner {
            query = query.filter(rows::server.eq(server).and(rows::user_id.eq(user)));
        }
        if let Some(status) = status {
            query = query.filter(rows::status.eq(status));
        }
        query
    };
    let page = query.page.unwrap_or(1).clamp(1, 1_000_000);
    let mut conn = db.lock().map_err(storage_error)?;
    let total = filter().count().get_result(&mut *conn).map_err(db_error)?;
    let items = filter()
        .order((rows::created_at.desc(), rows::id.desc()))
        .offset((page - 1) * PAGE_SIZE)
        .limit(PAGE_SIZE)
        .select(MediaRequest::as_select())
        .load(&mut *conn)
        .map_err(db_error)?;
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
    list(
        &runtime.library(),
        Some((&session.server, &session.id)),
        &query,
    )
    .map(Json)
}

async fn admin_list(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> ApiResult<Json<Page>> {
    require_admin(&runtime, &headers)?;
    list(&runtime.library(), None, &query).map(Json)
}

#[derive(Deserialize)]
struct NewRequest {
    kind: String,
    tmdb_id: i64,
}

async fn create(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<NewRequest>,
) -> ApiResult<Json<MediaRequest>> {
    let session = require_session(&runtime, &headers)?;
    if !matches!(input.kind.as_str(), "movie" | "tv") || input.tmdb_id <= 0 {
        return Err(fail(StatusCode::BAD_REQUEST, "求片条目无效"));
    }
    let db = runtime.library();
    let own_request = || {
        rows::table
            .filter(
                rows::server
                    .eq(&session.server)
                    .and(rows::user_id.eq(&session.id))
                    .and(rows::kind.eq(&input.kind))
                    .and(rows::tmdb_id.eq(input.tmdb_id)),
            )
            .select(MediaRequest::as_select())
    };
    {
        let mut conn = db.lock().map_err(storage_error)?;
        if let Some(existing) = own_request()
            .first(&mut *conn)
            .optional()
            .map_err(db_error)?
        {
            return Ok(Json(existing));
        }
    }
    let reply = tmdb::get(&runtime, &format!("/{}/{}", input.kind, input.tmdb_id), &[]).await?;
    let media = tmdb::media(&reply, &input.kind)
        .filter(|media| media.id == input.tmdb_id)
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "TMDB 中找不到可请求的条目"))?;
    let now = watch::now_ms();
    let mut conn = db.lock().map_err(storage_error)?;
    diesel::insert_into(rows::table)
        .values((
            rows::server.eq(&session.server),
            rows::user_id.eq(&session.id),
            rows::username.eq(&session.username),
            rows::kind.eq(&media.kind),
            rows::tmdb_id.eq(media.id),
            rows::title.eq(media.title),
            rows::poster.eq(media.poster),
            rows::status.eq("pending"),
            rows::note.eq(""),
            rows::created_at.eq(now),
            rows::updated_at.eq(now),
        ))
        .on_conflict_do_nothing()
        .execute(&mut *conn)
        .map_err(db_error)?;
    own_request().first(&mut *conn).map(Json).map_err(db_error)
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
    let affected = diesel::update(
        rows::table
            .find(id)
            .filter(rows::updated_at.eq(input.updated_at)),
    )
    .set((
        rows::status.eq(input.status),
        rows::note.eq(input.note.trim()),
        rows::updated_at.eq(watch::now_ms().max(input.updated_at.saturating_add(1))),
    ))
    .execute(&mut *conn)
    .map_err(db_error)?;
    if affected == 0 {
        return Err(fail(StatusCode::CONFLICT, "求片已更新，请刷新后再试"));
    }
    tracing::info!("updated media request {id}");
    rows::table
        .find(id)
        .select(MediaRequest::as_select())
        .first(&mut *conn)
        .map(Json)
        .map_err(db_error)
}
