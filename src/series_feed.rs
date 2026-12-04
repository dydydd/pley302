use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use serde_json::Value;

use crate::config::{MediaServerKind, normalize_user_id};
use crate::portal::MEDIA_HTTP;
use crate::tmdb::{MediaKind, Tmdb, TmdbError};
use crate::upstream;

pub(crate) const SCAN_PAGE: i32 = 4;
const ITEM_PAGE: usize = 200;

pub(crate) fn today() -> NaiveDate {
    DateTime::<Utc>::from_timestamp_millis(crate::watch::now_ms())
        .expect("current date")
        .with_timezone(&FixedOffset::east_opt(8 * 3600).expect("UTC+8"))
        .date_naive()
}

#[derive(Clone)]
pub(crate) struct Series {
    pub id: String,
    pub tmdb_id: i64,
    pub title: String,
}

impl Series {
    fn parse(value: &Value) -> Option<Self> {
        let id = value["Id"].as_str()?;
        normalize_user_id(id)?;
        Some(Self {
            id: id.into(),
            tmdb_id: provider_id(value)?,
            title: label(value, "Name"),
        })
    }
}

pub(crate) struct SeriesPage {
    pub shows: Vec<(i32, Series)>,
    pub next: Option<i32>,
}

pub(crate) struct LibraryFeed<'a> {
    host: &'a str,
    token: &'a str,
    kind: MediaServerKind,
}

impl<'a> LibraryFeed<'a> {
    pub(crate) fn new(host: &'a str, token: &'a str, kind: MediaServerKind) -> Self {
        Self {
            host: host.trim_end_matches('/'),
            token,
            kind,
        }
    }

    async fn items(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<(Vec<Value>, Option<usize>), &'static str> {
        let response = upstream::with_token(
            MEDIA_HTTP.get(format!("{}{path}", self.host)),
            self.kind,
            self.token,
        )
        .query(params)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|_| "无法连接媒体服务器")?;
        match response.status().as_u16() {
            200..=299 => {}
            401 | 403 => return Err("媒体服务器管理 API Key 无效或权限不足"),
            _ => return Err("媒体服务器未返回可用的媒体库数据"),
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| "无法读取媒体服务器响应")?;
        let total = body["TotalRecordCount"]
            .as_u64()
            .and_then(|value| value.try_into().ok());
        let items = body["Items"].as_array().ok_or("媒体服务器响应缺少 Items")?;
        Ok((items.clone(), total))
    }

    pub(crate) async fn ongoing(&self, offset: i32) -> Result<SeriesPage, &'static str> {
        let (items, total) = self
            .items(
                "/Items",
                &[
                    ("Recursive", "true"),
                    ("IncludeItemTypes", "Series"),
                    ("SeriesStatus", "Continuing"),
                    ("HasTmdbId", "true"),
                    ("Fields", "ProviderIds"),
                    ("SortBy", "SortName"),
                    ("StartIndex", &offset.to_string()),
                    ("Limit", &SCAN_PAGE.to_string()),
                ],
            )
            .await?;
        let next_offset = offset.saturating_add(items.len() as i32);
        let next = (!items.is_empty()
            && total.map_or(items.len() >= SCAN_PAGE as usize, |total| {
                (next_offset as usize) < total
            }))
        .then_some(next_offset);
        Ok(SeriesPage {
            shows: items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    Some((offset.saturating_add(index as i32), Series::parse(item)?))
                })
                .collect(),
            next,
        })
    }

    pub(crate) async fn matching(
        &self,
        kind: MediaKind,
        tmdb_id: i64,
    ) -> Result<Vec<Value>, &'static str> {
        self.matching_for(kind, tmdb_id, None).await
    }

    pub(crate) async fn matching_for(
        &self,
        kind: MediaKind,
        tmdb_id: i64,
        user: Option<&str>,
    ) -> Result<Vec<Value>, &'static str> {
        let desired_type = if kind == MediaKind::Movie {
            "Movie"
        } else {
            "Series"
        };
        let base = [
            ("Recursive", "true"),
            ("IncludeItemTypes", desired_type),
            ("Fields", "ProviderIds"),
            ("IsPlaceHolder", "false"),
        ];
        let matches = |item: &Value| {
            provider_id(item) == Some(tmdb_id)
                && is_physical_or_remote(item)
                && item["Type"].as_str() == Some(desired_type)
        };
        if self.kind != MediaServerKind::Jellyfin {
            let (items, _) = self
                .items(
                    "/Items",
                    &[
                        &base[..],
                        &[
                            ("AnyProviderIdEquals", &format!("Tmdb.{tmdb_id}")),
                            ("Limit", "30"),
                        ],
                    ]
                    .concat(),
                )
                .await?;
            return Ok(items.into_iter().filter(matches).collect());
        }

        // Jellyfin supports presence of a TMDB ID but omits Emby's exact-ID filter.
        let mut offset = 0;
        loop {
            let mut params = base.to_vec();
            if let Some(user) = user {
                params.push(("userId", user));
            }
            let start = offset.to_string();
            let limit = ITEM_PAGE.to_string();
            params.extend([
                ("HasTmdbId", "true"),
                ("EnableImages", "false"),
                ("EnableUserData", "false"),
                ("EnableTotalRecordCount", "true"),
                ("StartIndex", &start),
                ("Limit", &limit),
            ]);
            let (items, total) = self.items("/Items", &params).await?;
            let count = items.len();
            let matched: Vec<_> = items.into_iter().filter(matches).collect();
            offset += count;
            if !matched.is_empty()
                || count < ITEM_PAGE
                || total.is_some_and(|total| offset >= total)
            {
                return Ok(matched);
            }
        }
    }

    pub(crate) async fn episodes(
        &self,
        series: &str,
        season: i32,
    ) -> Result<HashSet<i32>, &'static str> {
        if normalize_user_id(series).is_none() {
            return Err("媒体服务器返回了无效的剧集 ID");
        }
        let path = format!("/Shows/{series}/Episodes");
        let mut offset = 0;
        let mut numbers = HashSet::new();
        loop {
            let (items, total) = self
                .items(
                    &path,
                    &[
                        ("Season", &season.to_string()),
                        ("EnableTotalRecordCount", "true"),
                        ("IsMissing", "false"),
                        ("IsPlaceHolder", "false"),
                        ("StartIndex", &offset.to_string()),
                        ("Limit", &ITEM_PAGE.to_string()),
                    ],
                )
                .await?;
            for item in &items {
                if item["ParentIndexNumber"].as_i64() == Some(i64::from(season))
                    && is_physical_or_remote(item)
                    && let Some(first) = positive(&item["IndexNumber"])
                {
                    let end = positive(&item["IndexNumberEnd"])
                        .unwrap_or(first)
                        .clamp(first, first.saturating_add(200));
                    numbers.extend(first..=end);
                }
            }
            offset += items.len();
            if items.len() < ITEM_PAGE || total.is_some_and(|total| offset >= total) {
                return Ok(numbers);
            }
            if offset >= 10_000 {
                return Err("媒体服务器剧集分页超出范围");
            }
        }
    }

    pub(crate) async fn visible_series(
        &self,
        user: &str,
        ids: &HashSet<&str>,
    ) -> Result<HashSet<String>, &'static str> {
        let jellyfin = self.kind == MediaServerKind::Jellyfin;
        let path = if jellyfin {
            "/Items".into()
        } else {
            format!("/Users/{}/Items", urlencoding::encode(user))
        };
        let ids: Vec<&str> = ids.iter().copied().collect();
        let mut visible = HashSet::new();
        for batch in ids.chunks(50) {
            let ids = batch.join(",");
            let mut params = vec![
                ("Recursive", "true"),
                ("Ids", ids.as_str()),
                ("IncludeItemTypes", "Series"),
                ("Limit", "50"),
            ];
            if jellyfin {
                params.push(("userId", user));
            }
            let (items, _) = self.items(&path, &params).await?;
            visible.extend(items.iter().filter_map(|item| {
                let id = item["Id"].as_str()?;
                batch.contains(&id).then(|| id.to_owned())
            }));
        }
        Ok(visible)
    }
}

/// The dated episode definitions returned by TMDB for an active season.
pub(crate) struct DatedEpisode {
    pub number: i32,
    pub date: NaiveDate,
    pub title: String,
}

pub(crate) struct Season {
    pub number: i32,
    pub episodes: Vec<DatedEpisode>,
}

#[derive(Clone, Copy)]
pub(crate) enum SeasonScope {
    Recent,
    OngoingSeries,
}

pub(crate) struct SeriesPlan {
    pub seasons: Vec<Season>,
}

impl SeriesPlan {
    pub(crate) async fn load(
        tmdb: &Tmdb<'_>,
        id: i64,
        scope: SeasonScope,
    ) -> Result<Self, TmdbError> {
        let metadata = tmdb.get_background(&format!("/tv/{id}")).await?;
        let ongoing = metadata["in_production"] == true
            || matches!(
                metadata["status"].as_str(),
                Some("Returning Series" | "In Production")
            );
        let known_seasons = metadata["seasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|season| positive(&season["season_number"]));
        let mut numbers = Vec::new();
        if matches!(scope, SeasonScope::OngoingSeries) {
            if ongoing {
                numbers.extend(known_seasons.clone());
            } else {
                return Ok(Self {
                    seasons: Vec::new(),
                });
            }
        }
        if numbers.is_empty() {
            for field in ["last_episode_to_air", "next_episode_to_air"] {
                if let Some(number) = positive(&metadata[field]["season_number"])
                    && !numbers.contains(&number)
                {
                    numbers.push(number);
                }
            }
        }
        if numbers.is_empty()
            && let Some(season) = known_seasons.max()
        {
            numbers.push(season);
        }
        let mut seasons = Vec::with_capacity(numbers.len());
        for number in numbers {
            let reply = match tmdb
                .get_background(&format!("/tv/{id}/season/{number}"))
                .await
            {
                Ok(reply) => reply,
                Err(TmdbError::NotFound) => continue,
                Err(err) => return Err(err),
            };
            let episodes = reply["episodes"]
                .as_array()
                .ok_or(TmdbError::Unavailable)?
                .iter()
                .filter_map(|episode| {
                    Some(DatedEpisode {
                        number: positive(&episode["episode_number"])?,
                        date: NaiveDate::parse_from_str(episode["air_date"].as_str()?, "%Y-%m-%d")
                            .ok()?,
                        title: label(episode, "name"),
                    })
                })
                .collect();
            seasons.push(Season { number, episodes });
        }
        Ok(Self { seasons })
    }
}

fn is_physical_or_remote(item: &Value) -> bool {
    item["IsPlaceHolder"] != true
        && item["IsMissing"] != true
        && item["LocationType"].as_str() != Some("Virtual")
}

fn provider_id(value: &Value) -> Option<i64> {
    let ids = value["ProviderIds"].as_object()?;
    let id = ids
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("tmdb"))?
        .1;
    id.as_i64()
        .or_else(|| id.as_str()?.parse().ok())
        .filter(|id| *id > 0)
}

fn positive(value: &Value) -> Option<i32> {
    i32::try_from(value.as_i64()?)
        .ok()
        .filter(|number| *number > 0)
}

fn label(value: &Value, field: &str) -> String {
    value[field]
        .as_str()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(300)
        .collect()
}
