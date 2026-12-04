use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::{delete, get};
use axum::{Json, Router};
use diesel::dsl::{count_star, sql};
use diesel::prelude::*;
use diesel::sql_types::BigInt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::admin::Runtime;
use crate::config::MediaServerKind;
use crate::portal::{ApiError, ApiResult, MEDIA_HTTP, Session, require_session};
use crate::schema::portal_favorites as favorites;
use crate::series_feed::LibraryFeed;
use crate::tmdb::{self, MediaKind};
use crate::upstream;
use crate::watch;

const MEDIA_FIELDS: &str = "ProviderIds,Overview,Genres,DateCreated";
const RECENT_LIMIT: usize = 12;
const PAGE_SIZE: i64 = 30;

/// Library and TMDB metadata stored with a favorite and returned to the portal.
#[derive(Clone, Serialize, Deserialize)]
struct Media {
    key: String,
    kind: MediaKind,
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
        .route("/api/portal/favorites/{key}", delete(remove_favorite))
        .route("/api/portal/lines", get(lines))
}

fn unavailable() -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, "媒体库暂时不可用，请稍后重试")
}

async fn upstream(
    user: &Session,
    path: &str,
    query: &[(&str, &str)],
) -> ApiResult<reqwest::Response> {
    let mut request = upstream::with_token(
        MEDIA_HTTP.get(format!("{}{path}", user.server)),
        user.server_kind,
        user.media_token(),
    )
    .query(query);
    if user.server_kind == MediaServerKind::Jellyfin && path.starts_with("/Items") {
        request = request.query(&[("userId", &user.id)]);
    }
    let response = request
        .timeout(Duration::from_secs(18))
        .send()
        .await
        .map_err(|_| unavailable())?;
    match response.status().as_u16() {
        200..=299 => Ok(response),
        401 => Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "媒体服务器登录已过期，请重新登录",
        )),
        403 => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "当前账号无权访问该媒体",
        )),
        404 => Err(ApiError::new(StatusCode::NOT_FOUND, "媒体库中找不到该条目")),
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
    if user.server_kind == MediaServerKind::Jellyfin {
        "/Items".into()
    } else {
        format!("/Users/{}/Items", urlencoding::encode(&user.id))
    }
}

fn validate_library_id(id: &str) -> Option<&str> {
    (!id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then_some(id)
}

async fn item(user: &Session, id: &str) -> ApiResult<Value> {
    let id = validate_library_id(id)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "无效的媒体库条目"))?;
    let result = upstream_json(user, &format!("{}/{id}", items_path(user)), &[]).await?;
    if result["Id"].as_str() != Some(id) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "媒体库中找不到该条目"));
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

impl Media {
    fn key(kind: MediaKind, tmdb_id: Option<i64>, emby_id: Option<&str>) -> Option<String> {
        if let Some(id) = tmdb_id {
            Some(format!("{kind}:{id}"))
        } else {
            Some(format!("library:{}", emby_id?))
        }
    }

    fn from_library(value: &Value) -> Option<Self> {
        let (kind, episode) = match value["Type"].as_str()? {
            "Movie" => (MediaKind::Movie, false),
            "Series" => (MediaKind::Tv, false),
            "Episode" => (MediaKind::Tv, true),
            _ => return None,
        };
        let library_id = validate_library_id(value["Id"].as_str()?)?;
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
            image = value["SeriesId"].as_str().and_then(validate_library_id);
        }
        let entry_date = date(value, "PremiereDate");
        let id = if episode { None } else { provider_id(value) };
        Some(Self {
            key: Self::key(kind, id, Some(library_id))?,
            kind,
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

    async fn from_tmdb(runtime: &Runtime, kind: MediaKind, id: i64) -> ApiResult<Self> {
        let value = runtime.tmdb().get(&format!("/{kind}/{id}"), &[]).await?;
        let brief = tmdb::Media::from_tmdb(&value, kind)
            .filter(|entry| entry.id == id)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "TMDB 中找不到该条目"))?;
        let date = date(
            &value,
            if kind == MediaKind::Movie {
                "release_date"
            } else {
                "first_air_date"
            },
        );
        Ok(Self {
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
}

async fn membership(user: &Session, kind: MediaKind, id: i64) -> ApiResult<Option<bool>> {
    if user.server_kind == MediaServerKind::Jellyfin {
        let items = LibraryFeed::new(&user.server, user.media_token(), user.server_kind)
            .matching_for(kind, id, Some(&user.id))
            .await
            .map_err(|_| unavailable())?;
        return Ok(Some(!items.is_empty()));
    }
    let value = upstream_json(
        user,
        &items_path(user),
        &[
            ("Recursive", "true"),
            (
                "IncludeItemTypes",
                if kind == MediaKind::Movie {
                    "Movie"
                } else {
                    "Series"
                },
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
    let mut media = Media::from_library(value)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "媒体库中找不到可用条目"))?;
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
    let (series_or_movie, episode) =
        tokio::join!(Media::from_tmdb(runtime, media.kind, id), async {
            match episode_path {
                Some(path) => runtime.tmdb().get(&path, &[]).await.ok(),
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
            Err(err) if err.status == StatusCode::NOT_FOUND && input.tmdb_id.is_some() => {}
            Err(err) => return Err(err),
        }
    }
    let kind = input.kind.as_deref().and_then(MediaKind::parse);
    let (Some(kind), Some(id)) = (kind, input.tmdb_id.filter(|id| *id > 0)) else {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "无效的媒体条目"));
    };
    let (metadata, available) = tokio::join!(
        Media::from_tmdb(runtime, kind, id),
        membership(user, kind, id)
    );
    let mut metadata = metadata?;
    metadata.in_library = match available {
        Ok(value) => value,
        Err(err) if err.status == StatusCode::UNAUTHORIZED => return Err(err),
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
        items.iter().filter_map(Media::from_library).collect(),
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
        .filter_map(Media::from_library)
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
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "没有可用海报"))?
        .to_owned();
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if data.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(ApiError::new(StatusCode::BAD_GATEWAY, "媒体库海报过大"));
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
    let mut conn = db.lock().map_err(ApiError::storage)?;
    let saved = diesel::select(diesel::dsl::exists(favorites::table.find((
        &user.server,
        &user.id,
        &entry.key,
    ))))
    .get_result::<bool>(&mut *conn)
    .map_err(ApiError::storage)?;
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
    let kind = query.kind.as_deref().and_then(MediaKind::parse);
    let page = query.page.unwrap_or(1).clamp(1, 1_000_000);
    let db = runtime.library();
    let mut conn = db.lock().map_err(ApiError::storage)?;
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
        .map_err(ApiError::storage)?;
    let mut filter = owned().into_boxed();
    if let Some(kind) = kind {
        filter = filter.filter(favorites::kind.eq(kind.as_str()));
    }
    let count = match kind {
        Some(MediaKind::Movie) => movies,
        Some(MediaKind::Tv) => series,
        _ => all,
    };
    let items: Vec<Media> = filter
        .order((favorites::created_at.desc(), favorites::media_key.asc()))
        .select(favorites::media)
        .offset((page - 1) * PAGE_SIZE)
        .limit(PAGE_SIZE)
        .load::<String>(&mut *conn)
        .map_err(ApiError::storage)?
        .into_iter()
        .map(|json| serde_json::from_str(&json).map_err(ApiError::storage))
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
    let stored = serde_json::to_string(&entry).map_err(ApiError::storage)?;
    let db = runtime.library();
    let mut conn = db.lock().map_err(ApiError::storage)?;
    diesel::insert_into(favorites::table)
        .values((
            favorites::server.eq(&user.server),
            favorites::user_id.eq(&user.id),
            favorites::media_key.eq(&entry.key),
            favorites::kind.eq(entry.kind.as_str()),
            favorites::media.eq(stored),
            favorites::rating.eq(entry.rating),
            favorites::created_at.eq(watch::now_ms()),
        ))
        .on_conflict_do_nothing()
        .execute(&mut *conn)
        .map_err(ApiError::storage)?;
    Ok(Json(entry))
}

async fn remove_favorite(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let db = runtime.library();
    let mut conn = db.lock().map_err(ApiError::storage)?;
    diesel::delete(favorites::table.find((&user.server, &user.id, key)))
        .execute(&mut *conn)
        .map_err(ApiError::storage)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn lines(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_session(&runtime, &headers)?;
    let config = runtime.config();
    let ports = runtime.ports();
    let groups = futures_util::future::join_all(config.enabled().filter_map(|server| {
        let published = server.published_lines();
        if published.is_empty() {
            return None;
        }
        let listening = ports.contains(&server.proxy_port);
        Some(async move {
            let online = listening
                && MEDIA_HTTP
                    .get(server.upstream_url("/System/Info/Public"))
                    .timeout(Duration::from_secs(5))
                    .send()
                    .await
                    .is_ok_and(|response| response.status().is_success());
            published.into_iter().map(move |(name, address)| {
                json!({
                    "name": name,
                    "server_name": server.name,
                    "port": server.proxy_port,
                    "kind": server.kind(),
                    "base_path": address.path().trim_end_matches('/'),
                    "public_address": address.as_str(),
                    "online": online,
                })
            })
        })
    }))
    .await;
    let lines: Vec<_> = groups.into_iter().flatten().collect();
    Ok(Json(json!({"items": lines})))
}
