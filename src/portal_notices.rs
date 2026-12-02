use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use diesel::prelude::*;
use diesel::sql_types::{BigInt, Bool, Nullable, Text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::admin::{Runtime, require_admin};
use crate::portal::{ApiResult, fail, require_session, storage_error};
use crate::schema::portal_notices as notices;
use crate::watch;

const PAGE_SIZE: i64 = 30;

#[derive(Serialize, QueryableByName)]
struct Notice {
    #[diesel(sql_type = BigInt)]
    id: i64,
    #[diesel(sql_type = Text)]
    title: String,
    #[diesel(sql_type = Text)]
    body: String,
    #[diesel(sql_type = Nullable<BigInt>)]
    request_id: Option<i64>,
    #[diesel(sql_type = BigInt)]
    created_at: i64,
    #[diesel(sql_type = Bool)]
    unread: bool,
}

#[derive(QueryableByName)]
struct Counts {
    #[diesel(sql_type = BigInt)]
    total: i64,
    #[diesel(sql_type = BigInt)]
    unread: i64,
}

#[derive(Deserialize)]
struct Page {
    page: Option<i64>,
}

#[derive(Deserialize)]
struct Read {
    id: Option<i64>,
}

#[derive(Deserialize)]
struct Announcement {
    title: String,
    body: String,
}

pub(crate) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/api/portal/notices", get(inbox))
        .route("/api/portal/notices/read", post(mark_read))
        .route("/api/v1/announcements", get(announcements).post(publish))
}

const VISIBLE: &str = "((n.server = ?1 AND n.user_id = ?2) OR (n.server = '' AND n.user_id = ''))";
const INBOX: &str = "FROM portal_notices n LEFT JOIN portal_notice_reads r \
    ON r.notice_id = n.id AND r.server = ?1 AND r.user_id = ?2";

async fn inbox(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(input): Query<Page>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let page = input.page.unwrap_or(1).clamp(1, 1_000_000);
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
    let counts = diesel::sql_query(format!(
        "SELECT COUNT(*) AS total, COUNT(CASE WHEN r.notice_id IS NULL THEN 1 END) AS unread {INBOX} WHERE {VISIBLE}"
    )).bind::<Text, _>(&user.server).bind::<Text, _>(&user.id)
        .get_result::<Counts>(&mut *conn).map_err(db_error)?;
    let items = diesel::sql_query(format!(
        "SELECT n.id, n.title, n.body, n.request_id, n.created_at, r.notice_id IS NULL AS unread \
        {INBOX} WHERE {VISIBLE} ORDER BY n.id DESC LIMIT ?3 OFFSET ?4"
    ))
    .bind::<Text, _>(&user.server)
    .bind::<Text, _>(&user.id)
    .bind::<BigInt, _>(PAGE_SIZE)
    .bind::<BigInt, _>((page - 1) * PAGE_SIZE)
    .load::<Notice>(&mut *conn)
    .map_err(db_error)?;
    Ok(Json(
        json!({"items": items, "page": page, "total": counts.total, "unread": counts.unread}),
    ))
}

async fn mark_read(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<Read>,
) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
    diesel::sql_query(format!(
        "INSERT OR IGNORE INTO portal_notice_reads (notice_id, server, user_id) \
         SELECT n.id, ?1, ?2 FROM portal_notices n WHERE {VISIBLE} AND (?3 IS NULL OR n.id = ?3)"
    ))
    .bind::<Text, _>(&user.server)
    .bind::<Text, _>(&user.id)
    .bind::<Nullable<BigInt>, _>(input.id)
    .execute(&mut *conn)
    .map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn announcements(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    require_admin(&runtime, &headers)?;
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
    let items = diesel::sql_query(
        "SELECT id, title, body, request_id, created_at, 0 AS unread FROM portal_notices
         WHERE server = '' AND user_id = '' ORDER BY id DESC LIMIT 30",
    )
    .load::<Notice>(&mut *conn)
    .map_err(db_error)?;
    Ok(Json(json!({"items": items})))
}

async fn publish(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<Announcement>,
) -> ApiResult<StatusCode> {
    require_admin(&runtime, &headers)?;
    let title = input.title.trim();
    let body = input.body.trim();
    if title.is_empty()
        || title.chars().count() > 100
        || body.is_empty()
        || body.chars().count() > 3000
    {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "请填写公告标题和正文，标题最多 100 字，正文最多 3000 字",
        ));
    }
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
    diesel::insert_into(notices::table)
        .values((
            notices::server.eq(""),
            notices::user_id.eq(""),
            notices::title.eq(title),
            notices::body.eq(body),
            notices::created_at.eq(watch::now_ms()),
        ))
        .execute(&mut *conn)
        .map_err(db_error)?;
    Ok(StatusCode::CREATED)
}

pub(crate) fn request_update(
    conn: &mut SqliteConnection,
    id: i64,
    title: &str,
    body: &str,
) -> QueryResult<()> {
    diesel::sql_query(
        "INSERT INTO portal_notices (server, user_id, title, body, request_id, created_at)
         SELECT server, user_id, ?2, ?3, ?1, ?4 FROM (
           SELECT server, user_id FROM media_requests WHERE id = ?1
           UNION SELECT server, user_id FROM request_support WHERE request_id = ?1
         )",
    )
    .bind::<BigInt, _>(id)
    .bind::<Text, _>(title)
    .bind::<Text, _>(body)
    .bind::<BigInt, _>(watch::now_ms())
    .execute(conn)?;
    Ok(())
}

fn db_error(err: diesel::result::Error) -> crate::portal::ApiError {
    storage_error(err.to_string())
}
