use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use diesel::dsl::{count_star, sql};
use diesel::prelude::*;
use diesel::sql_types::BigInt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::admin::Runtime;
use crate::portal::{ApiResult, MEDIA_HTTP, Session, fail, require_session, storage_error};
use crate::schema::portal_favorites as favorites;
use crate::{tmdb, watch};

const MEDIA_FIELDS: &str = "ProviderIds,Overview,Genres,DateCreated";
const RECENT_LIMIT: usize = 12;
const PAGE_SIZE: i64 = 30;

#[derive(Clone, Serialize, Deserialize)]
struct Media {
    key: String,
    kind: String,
    id: Option<i64>,
    library_id: Option<String>,
    title: String,
    year: String,
    poster: String,
    overview: String,
    date: String,
    rating: Option<f64>,
    genres: Vec<String>,
    episode: bool,
    in_library: Option<bool>,
}

#[derive(Deserialize)]
struct MediaInput {
    kind: Option<String>,
    tmdb_id: Option<i64>,
    library_id: Option<String>,
}

pub(crate) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/api/portal/library", get(library))
        .route("/api/portal/library/{id}/poster", get(poster))
        .route("/api/portal/media", get(detail))
        .route(
            "/api/portal/favorites",
            get(favorite_list).post(add_favorite),
        )
        .route(
            "/api/portal/favorites/{key}",
            axum::routing::delete(remove_favorite),
        )
        .route("/api/portal/lines", get(lines))
}

fn unavailable() -> crate::portal::ApiError {
    fail(StatusCode::BAD_GATEWAY, "媒体库暂时不可用，请稍后重试")
}

async fn upstream(
    user: &Session,
    path: &str,
    query: &[(&str, &str)],
) -> ApiResult<reqwest::Response> {
    let response = MEDIA_HTTP
        .get(format!("{}{path}", user.server))
        .header("X-Emby-Token", user.media_token())
        .query(query)
        .timeout(Duration::from_secs(18))
        .send()
        .await
        .map_err(|_| unavailable())?;
    match response.status().as_u16() {
        200..=299 => Ok(response),
        401 => Err(fail(
            StatusCode::UNAUTHORIZED,
            "媒体服务器登录已过期，请重新登录",
        )),
        403 => Err(fail(StatusCode::FORBIDDEN, "当前账号无权访问该媒体")),
        404 => Err(fail(StatusCode::NOT_FOUND, "媒体库中找不到该条目")),
        _ => Err(unavailable()),
    }
}

async fn upstream_json(user: &Session, path: &str, query: &[(&str, &str)]) -> ApiResult<Value> {
    upstream(user, path, query)
        .await?
        .json()
        .await
        .map_err(|_| unavailable())
}

fn items_path(user: &Session) -> String {
    format!("/Users/{}/Items", urlencoding::encode(&user.id))
}

fn library_id(id: &str) -> Option<&str> {
    (!id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then_some(id)
}

async fn item(user: &Session, id: &str) -> ApiResult<Value> {
    let id = library_id(id).ok_or_else(|| fail(StatusCode::BAD_REQUEST, "无效的媒体库条目"))?;
    let result = upstream_json(user, &format!("{}/{id}", items_path(user)), &[]).await?;
    if result["Id"].as_str() != Some(id) {
        return Err(fail(StatusCode::NOT_FOUND, "媒体库中找不到该条目"));
    }
    Ok(result)
}

fn provider_id(value: &Value) -> Option<i64> {
    let (_, id) = value["ProviderIds"]
        .as_object()?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("tmdb"))?;
    id.as_i64()
        .or_else(|| id.as_str()?.parse().ok())
        .filter(|id| *id > 0)
}

fn text(value: &Value, key: &str, limit: usize) -> String {
    value[key]
        .as_str()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(limit)
        .collect()
}

fn date(value: &Value, key: &str) -> String {
    text(value, key, 10)
}

fn rating(value: &Value) -> Option<f64> {
    value["vote_average"]
        .as_f64()
        .filter(|score| *score > 0.0 && *score <= 10.0)
}

fn key(kind: &str, tmdb_id: Option<i64>, emby_id: Option<&str>) -> Option<String> {
    if let Some(id) = tmdb_id {
        Some(format!("{kind}:{id}"))
    } else {
        Some(format!("library:{}", emby_id?))
    }
}

fn from_library(value: &Value) -> Option<Media> {
    let (kind, episode) = match value["Type"].as_str()? {
        "Movie" => ("movie", false),
        "Series" => ("tv", false),
        "Episode" => ("tv", true),
        _ => return None,
    };
    let library_id = library_id(value["Id"].as_str()?)?;
    let name = text(value, "Name", 300);
    if name.is_empty() {
        return None;
    }
    let series = text(value, "SeriesName", 300);
    let title = if episode && !series.is_empty() && series != name {
        format!("{series} · {name}")
    } else {
        name
    };
    let mut image = value["ImageTags"]["Primary"].as_str().map(|_| library_id);
    if image.is_none() && episode && value["SeriesPrimaryImageTag"].as_str().is_some() {
        image = value["SeriesId"].as_str().and_then(self::library_id);
    }
    let entry_date = date(value, "PremiereDate");
    let id = if episode { None } else { provider_id(value) };
    Some(Media {
        key: key(kind, id, Some(library_id))?,
        kind: kind.into(),
        id,
        library_id: Some(library_id.into()),
        title,
        year: value["ProductionYear"].as_i64().map_or_else(
            || entry_date.get(..4).unwrap_or_default().into(),
            |year| year.to_string(),
        ),
        date: entry_date,
        overview: text(value, "Overview", 20_000),
        poster: image.map_or_else(String::new, |id| format!("/api/portal/library/{id}/poster")),
        genres: value["Genres"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(20)
            .map(str::to_owned)
            .collect(),
        rating: None,
        episode,
        in_library: Some(true),
    })
}

async fn tmdb_media(runtime: &Runtime, kind: &str, id: i64) -> ApiResult<Media> {
    let value = tmdb::get(runtime, &format!("/{kind}/{id}"), &[]).await?;
    let brief = tmdb::media(&value, kind)
        .filter(|entry| entry.id == id)
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "TMDB 中找不到该条目"))?;
    let date = date(
        &value,
        if kind == "movie" {
            "release_date"
        } else {
            "first_air_date"
        },
    );
    Ok(Media {
        key: format!("{kind}:{id}"),
        kind: brief.kind,
        id: Some(id),
        library_id: None,
        title: brief.title,
        year: brief.year,
        poster: brief.poster,
        overview: text(&value, "overview", 20_000),
        date,
        rating: rating(&value),
        genres: value["genres"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|genre| genre["name"].as_str())
            .take(20)
            .map(str::to_owned)
            .collect(),
        episode: false,
        in_library: None,
    })
}

async fn membership(user: &Session, kind: &str, id: i64) -> ApiResult<Option<bool>> {
    let value = upstream_json(
        user,
        &items_path(user),
        &[
            ("Recursive", "true"),
            (
                "IncludeItemTypes",
                if kind == "movie" { "Movie" } else { "Series" },
            ),
            ("AnyProviderIdEquals", &format!("Tmdb.{id}")),
            ("Fields", "ProviderIds"),
            ("Limit", "5"),
        ],
    )
    .await?;
    let Some(items) = value["Items"].as_array() else {
        return Ok(None);
    };
    if items.iter().any(|item| provider_id(item) == Some(id)) {
        Ok(Some(true))
    } else if items.is_empty() {
        Ok(Some(false))
    } else {
        // Some compatible servers ignore the provider filter.
        Ok(None)
    }
}

async fn library_detail(runtime: &Runtime, user: &Session, value: &Value) -> ApiResult<Media> {
    let mut media =
        from_library(value).ok_or_else(|| fail(StatusCode::NOT_FOUND, "媒体库中找不到可用条目"))?;
    let metadata_id = if let Some(series) = value["SeriesId"].as_str().filter(|_| media.episode) {
        item(user, series)
            .await
            .ok()
            .and_then(|series| provider_id(&series))
    } else {
        media.id
    };
    let Some(id) = metadata_id else {
        return Ok(media);
    };
    let episode_path = match (
        value["ParentIndexNumber"].as_i64(),
        value["IndexNumber"].as_i64(),
    ) {
        (Some(season), Some(number)) if media.episode && season >= 0 && number > 0 => {
            Some(format!("/tv/{id}/season/{season}/episode/{number}"))
        }
        _ => None,
    };
    let (series_or_movie, episode) = tokio::join!(tmdb_media(runtime, &media.kind, id), async {
        match episode_path {
            Some(path) => tmdb::get(runtime, &path, &[]).await.ok(),
            None => None,
        }
    });
    if let Ok(metadata) = series_or_movie {
        if media.poster.is_empty() {
            media.poster = metadata.poster;
        }
        if !metadata.genres.is_empty() {
            media.genres = metadata.genres;
        }
        if !media.episode {
            if !metadata.overview.is_empty() {
                media.overview = metadata.overview;
            }
            if !metadata.date.is_empty() {
                media.date = metadata.date;
            }
            media.rating = metadata.rating;
        }
    }
    if let Some(episode) = episode {
        let overview = text(&episode, "overview", 20_000);
        if !overview.is_empty() {
            media.overview = overview;
        }
        let aired = date(&episode, "air_date");
        if !aired.is_empty() {
            media.date = aired;
        }
        media.rating = rating(&episode);
    }
    Ok(media)
}

async fn media(runtime: &Runtime, user: &Session, input: MediaInput) -> ApiResult<Media> {
    if let Some(id) = &input.library_id {
        match item(user, id).await {
            Ok(value) => return library_detail(runtime, user, &value).await,
            Err(error) if error.0 == StatusCode::NOT_FOUND && input.tmdb_id.is_some() => {}
            Err(error) => return Err(error),
        }
    }
    let kind = input
        .kind
        .filter(|kind| matches!(kind.as_str(), "movie" | "tv"));
    let (Some(kind), Some(id)) = (kind, input.tmdb_id.filter(|id| *id > 0)) else {
        return Err(fail(StatusCode::BAD_REQUEST, "无效的媒体条目"));
    };
    let (metadata, available) =
        tokio::join!(tmdb_media(runtime, &kind, id), membership(user, &kind, id));
    let mut metadata = metadata?;
    metadata.in_library = match available {
        Ok(value) => value,
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => return Err(error),
        Err(_) => None,
    };
    Ok(metadata)
}

async fn sorted_items(user: &Session, kind: &str) -> ApiResult<(Option<i64>, Vec<Media>)> {
    let data = upstream_json(
        user,
        &items_path(user),
        &[
            ("Recursive", "true"),
            ("IncludeItemTypes", kind),
            ("SortBy", "DateCreated"),
            ("SortOrder", "Descending"),
            ("Limit", &RECENT_LIMIT.to_string()),
            ("Fields", MEDIA_FIELDS),
            ("EnableTotalRecordCount", "true"),
        ],
    )
    .await?;
    let items = data["Items"].as_array().ok_or_else(unavailable)?;
    Ok((
        data["TotalRecordCount"].as_i64(),
        items.iter().filter_map(from_library).collect(),
    ))
}

async fn latest_episodes(user: &Session) -> ApiResult<Vec<Media>> {
    let data = upstream_json(
        user,
        &format!("{}/Latest", items_path(user)),
        &[
            ("IncludeItemTypes", "Episode"),
            ("GroupItems", "false"),
            ("Limit", &RECENT_LIMIT.to_string()),
            ("Fields", MEDIA_FIELDS),
        ],
    )
    .await?;
    Ok(data
        .as_array()
        .ok_or_else(unavailable)?
        .iter()
        .filter_map(from_library)
        .collect())
}

async fn library(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let (movies, series, episodes) = tokio::join!(
        sorted_items(&user, "Movie"),
        sorted_items(&user, "Series"),
        latest_episodes(&user),
    );
    let (movie_count, movies) = movies?;
    let (series_count, series) = series?;
    let recent_tv = match episodes {
        Ok(episodes) if !episodes.is_empty() => episodes,
        _ => series,
    };
    Ok(Json(
        json!({"movie_count": movie_count, "series_count": series_count, "movies": movies, "series": recent_tv}),
    ))
}

async fn poster(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Response<Body>> {
    let user = require_session(&runtime, &headers)?;
    item(&user, &id).await?;
    let mut response = upstream(
        &user,
        &format!("/Items/{id}/Images/Primary"),
        &[("MaxWidth", "384")],
    )
    .await?;
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|mime| mime.split(';').next())
        .filter(|mime| {
            matches!(
                *mime,
                "image/jpeg" | "image/png" | "image/webp" | "image/avif" | "image/gif"
            )
        })
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "没有可用海报"))?
        .to_owned();
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if data.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(fail(StatusCode::BAD_GATEWAY, "媒体库海报过大"));
        }
        data.extend_from_slice(&chunk);
    }
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "private, max-age=900")
        .header(header::VARY, "Cookie")
        .body(Body::from(data))
        .map_err(|_| unavailable())
}

async fn detail(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(input): Query<MediaInput>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let entry = media(&runtime, &user, input).await?;
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
    let saved = diesel::select(diesel::dsl::exists(favorites::table.find((
        &user.server,
        &user.id,
        &entry.key,
    ))))
    .get_result::<bool>(&mut *conn)
    .map_err(db_error)?;
    Ok(Json(json!({"item": entry, "favorite": saved})))
}

#[derive(Deserialize)]
struct FavoriteQuery {
    kind: Option<String>,
    page: Option<i64>,
}

async fn favorite_list(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<FavoriteQuery>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let kind = query
        .kind
        .as_deref()
        .filter(|kind| matches!(*kind, "movie" | "tv"));
    let page = query.page.unwrap_or(1).clamp(1, 1_000_000);
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
    let owned = || {
        favorites::table
            .filter(favorites::server.eq(&user.server))
            .filter(favorites::user_id.eq(&user.id))
    };
    let (all, movies, series, rated) = owned()
        .select((
            count_star(),
            sql::<BigInt>("COUNT(CASE WHEN kind = 'movie' THEN 1 END)"),
            sql::<BigInt>("COUNT(CASE WHEN kind = 'tv' THEN 1 END)"),
            sql::<BigInt>("COUNT(rating)"),
        ))
        .first::<(i64, i64, i64, i64)>(&mut *conn)
        .map_err(db_error)?;
    let mut filter = owned().into_boxed();
    if let Some(kind) = kind {
        filter = filter.filter(favorites::kind.eq(kind));
    }
    let count = match kind {
        Some("movie") => movies,
        Some("tv") => series,
        _ => all,
    };
    let items: Vec<Media> = filter
        .order((favorites::created_at.desc(), favorites::media_key.asc()))
        .select(favorites::media)
        .offset((page - 1) * PAGE_SIZE)
        .limit(PAGE_SIZE)
        .load::<String>(&mut *conn)
        .map_err(db_error)?
        .into_iter()
        .map(|json| serde_json::from_str(&json).map_err(|err| storage_error(err.to_string())))
        .collect::<ApiResult<_>>()?;
    Ok(Json(json!({
        "items": items, "page": page, "total": count,
        "stats": {"total": all, "movie": movies, "tv": series, "rated": rated}
    })))
}

async fn add_favorite(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<MediaInput>,
) -> ApiResult<Json<Media>> {
    let user = require_session(&runtime, &headers)?;
    let entry = media(&runtime, &user, input).await?;
    let stored = serde_json::to_string(&entry).map_err(|err| storage_error(err.to_string()))?;
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
    diesel::insert_into(favorites::table)
        .values((
            favorites::server.eq(&user.server),
            favorites::user_id.eq(&user.id),
            favorites::media_key.eq(&entry.key),
            favorites::kind.eq(&entry.kind),
            favorites::media.eq(stored),
            favorites::rating.eq(entry.rating),
            favorites::created_at.eq(watch::now_ms()),
        ))
        .on_conflict_do_nothing()
        .execute(&mut *conn)
        .map_err(db_error)?;
    Ok(Json(entry))
}

async fn remove_favorite(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let db = runtime.library();
    let mut conn = db.lock().map_err(storage_error)?;
    diesel::delete(favorites::table.find((&user.server, &user.id, key)))
        .execute(&mut *conn)
        .map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn lines(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_session(&runtime, &headers)?;
    let config = runtime.config();
    let ports = runtime.ports();
    let lines = futures_util::future::join_all(config.enabled().map(|server| {
        let listening = ports.contains(&server.proxy_port);
        async move {
            let online = listening && MEDIA_HTTP.get(format!("{}/System/Info/Public", server.host.trim_end_matches('/')))
                .timeout(Duration::from_secs(5)).send().await.is_ok_and(|response| response.status().is_success());
            let public = url::Url::parse(&server.public_address).ok()
                .filter(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
                    && url.username().is_empty() && url.password().is_none());
            json!({"name": server.name, "port": server.proxy_port, "public_address": public.map(|url| url.to_string()), "online": online})
        }
    })).await;
    Ok(Json(json!({"items": lines})))
}

fn db_error(err: diesel::result::Error) -> crate::portal::ApiError {
    storage_error(err.to_string())
}
