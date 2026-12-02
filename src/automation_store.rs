use std::collections::HashSet;

use chrono::NaiveDate;
use diesel::dsl::sql;
use diesel::prelude::*;
use diesel::result::Error as DbError;
use diesel::sql_types::{Nullable, Text};
use serde::{Deserialize, Serialize};

use crate::library::Library;
use crate::moviepilot::Subscription;
use crate::portal_notices;
use crate::schema::{
    media_requests as requests, media_scan_progress as progress,
    moviepilot_submissions as submissions, portal_favorites as favorites,
    tracked_episodes as episodes,
};
use crate::series_feed::{Season, Series};
use crate::tmdb::MediaKind;

#[derive(Deserialize, Serialize)]
pub(crate) struct RequestTarget {
    pub season: i32,
    pub episodes: Vec<i32>,
}

pub(crate) struct QueuedRequest {
    pub id: i64,
    pub tmdb_id: i64,
    pub kind: MediaKind,
    pub title: String,
    pub revision: i64,
    pub target: String,
}

impl QueuedRequest {
    pub(crate) fn season_target(&self) -> Option<RequestTarget> {
        serde_json::from_str(&self.target).ok()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum JobState {
    Waiting,
    Queued,
    Submitted,
    Error,
    Fulfilled,
}

impl JobState {
    pub(crate) const fn value(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Queued => "queued",
            Self::Submitted => "submitted",
            Self::Error => "error",
            Self::Fulfilled => "fulfilled",
        }
    }
}

#[derive(Queryable, Selectable, Serialize)]
#[diesel(table_name = episodes)]
pub(crate) struct EpisodeRow {
    pub tmdb_id: i64,
    pub season: i32,
    pub episode: i32,
    pub series_id: String,
    pub series_title: String,
    pub episode_title: String,
    pub air_date: String,
    pub available: bool,
    pub repair_state: String,
}

#[derive(Serialize)]
pub(crate) struct CalendarEpisode {
    #[serde(flatten)]
    pub episode: EpisodeRow,
    pub poster: String,
    pub fallback_poster: Option<String>,
}

#[derive(Queryable, Serialize)]
pub(crate) struct ScanProgress {
    pub next_offset: i32,
    pub next_at: i64,
    pub last_scan: i64,
    pub error: String,
}

#[derive(Queryable)]
pub(crate) struct RepairTarget {
    pub tmdb_id: i64,
    pub season: i32,
    pub series_id: String,
}

impl Library {
    pub(crate) fn approved_jobs(&self, server: &str) -> Result<Vec<QueuedRequest>, String> {
        let mut conn = self.lock()?;
        requests::table
            .filter(requests::server.eq(server))
            .filter(requests::status.eq("approved"))
            .filter(requests::automation_status.ne(""))
            .select((
                requests::id,
                requests::tmdb_id,
                requests::kind,
                requests::title,
                requests::updated_at,
                requests::automation_target,
            ))
            .order((requests::automation_checked_at.asc(), requests::id.asc()))
            .limit(12)
            .load::<(i64, i64, String, String, i64, String)>(&mut *conn)
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|(id, tmdb_id, kind, title, revision, target)| {
                        Some(QueuedRequest {
                            id,
                            tmdb_id,
                            kind: MediaKind::parse(&kind)?,
                            title,
                            revision,
                            target,
                        })
                    })
                    .collect()
            })
            .map_err(|err| err.to_string())
    }

    pub(crate) fn watches_downloads(&self) -> Result<bool, String> {
        let mut conn = self.lock()?;
        diesel::select(diesel::dsl::exists(
            requests::table
                .filter(requests::status.eq("approved"))
                .filter(requests::automation_status.eq(JobState::Submitted.value())),
        ))
        .get_result(&mut *conn)
        .map_err(|err| err.to_string())
    }

    pub(crate) fn still_approved(&self, request: &QueuedRequest) -> Result<bool, String> {
        let mut conn = self.lock()?;
        diesel::select(diesel::dsl::exists(
            requests::table
                .find(request.id)
                .filter(requests::status.eq("approved"))
                .filter(requests::updated_at.eq(request.revision)),
        ))
        .get_result(&mut *conn)
        .map_err(|err| err.to_string())
    }

    pub(crate) fn note_automation(
        &self,
        request: &QueuedRequest,
        state: JobState,
        message: &str,
        target: Option<&RequestTarget>,
        now: i64,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        let target = match target {
            Some(target) => serde_json::to_string(target).map_err(|err| err.to_string())?,
            None => request.target.clone(),
        };
        conn.immediate_transaction(|conn| {
            let current = || {
                requests::table
                    .find(request.id)
                    .filter(requests::status.eq("approved"))
                    .filter(requests::updated_at.eq(request.revision))
            };
            let rows = diesel::update(current())
                .set((
                    requests::automation_status.eq(state.value()),
                    requests::automation_note.eq(message),
                    requests::automation_target.eq(target),
                    requests::automation_checked_at.eq(now),
                ))
                .execute(conn)?;
            if rows > 0 && matches!(state, JobState::Fulfilled) {
                diesel::update(current())
                    .set((
                        requests::status.eq("fulfilled"),
                        requests::updated_at.eq(now.max(request.revision.saturating_add(1))),
                    ))
                    .execute(conn)?;
                portal_notices::request_update(
                    conn,
                    request.id,
                    "求片已入库",
                    &format!("「{}」已在 Emby 媒体库核实入库。", request.title),
                )?;
            }
            Ok::<_, DbError>(())
        })
        .map_err(|err| err.to_string())
    }

    pub(crate) fn recent_submission(
        &self,
        origin: &str,
        target: Subscription,
        after: i64,
    ) -> Result<Option<i64>, String> {
        let mut conn = self.lock()?;
        submissions::table
            .find((
                origin,
                target.kind.as_str(),
                target.tmdb_id,
                target.season.unwrap_or(0),
            ))
            .filter(submissions::submitted_at.gt(after))
            .select(submissions::remote_id)
            .first(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn save_submission(
        &self,
        origin: &str,
        target: Subscription,
        id: i64,
        now: i64,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        diesel::replace_into(submissions::table)
            .values((
                submissions::origin.eq(origin),
                submissions::kind.eq(target.kind.as_str()),
                submissions::tmdb_id.eq(target.tmdb_id),
                submissions::season.eq(target.season.unwrap_or(0)),
                submissions::remote_id.eq(id),
                submissions::submitted_at.eq(now),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn scan_progress(&self, server: &str) -> Result<Option<ScanProgress>, String> {
        let mut conn = self.lock()?;
        progress::table
            .find(server)
            .select((
                progress::next_offset,
                progress::next_at,
                progress::last_scan,
                progress::error,
            ))
            .first(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn save_scan(
        &self,
        server: &str,
        offset: i32,
        next: i64,
        last: i64,
        error: &str,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        diesel::replace_into(progress::table)
            .values((
                progress::server.eq(server),
                progress::next_offset.eq(offset),
                progress::next_at.eq(next),
                progress::last_scan.eq(last),
                progress::error.eq(error),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn save_episodes(
        &self,
        server: &str,
        series: &Series,
        season: &Season,
        available: &HashSet<i32>,
        now: i64,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        conn.immediate_transaction(|conn| {
            for item in &season.episodes {
                let key = (server, series.tmdb_id, season.number, item.number);
                let present = available.contains(&item.number);
                let previous = episodes::table
                    .find(key)
                    .select((episodes::available, episodes::repair_state))
                    .first::<(bool, String)>(conn)
                    .optional()?;
                let state = match previous {
                    Some((false, state)) if present && !state.is_empty() => {
                        JobState::Fulfilled.value().to_owned()
                    }
                    Some((old, state)) if old == present => state,
                    _ => String::new(),
                };
                diesel::replace_into(episodes::table)
                    .values((
                        episodes::server.eq(server),
                        episodes::tmdb_id.eq(series.tmdb_id),
                        episodes::season.eq(season.number),
                        episodes::episode.eq(item.number),
                        episodes::series_id.eq(&series.id),
                        episodes::series_title.eq(&series.title),
                        episodes::episode_title.eq(&item.title),
                        episodes::air_date.eq(item.date.to_string()),
                        episodes::available.eq(present),
                        episodes::repair_state.eq(state),
                        episodes::checked_at.eq(now),
                    ))
                    .execute(conn)?;
            }
            Ok::<_, DbError>(())
        })
        .map_err(|err| err.to_string())
    }

    pub(crate) fn favorite_calendar(
        &self,
        server: &str,
        user: &str,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Result<Vec<CalendarEpisode>, String> {
        let mut conn = self.lock()?;
        // Favorites created before a series had a TMDB ID still have a library key.
        let rows: Vec<(EpisodeRow, Option<String>)> = episodes::table
            .inner_join(
                favorites::table.on(favorites::server.eq(episodes::server).and(
                    favorites::media_key
                        .eq(sql::<Text>("'tv:' || tracked_episodes.tmdb_id"))
                        .or(favorites::media_key
                            .eq(sql::<Text>("'library:' || tracked_episodes.series_id"))),
                )),
            )
            .filter(episodes::server.eq(server))
            .filter(favorites::user_id.eq(user))
            .filter(favorites::kind.eq(MediaKind::Tv.as_str()))
            .filter(episodes::air_date.ge(start.to_string()))
            .filter(episodes::air_date.lt(end.to_string()))
            .select((
                EpisodeRow::as_select(),
                sql::<Nullable<Text>>("json_extract(portal_favorites.media, '$.poster')"),
            ))
            .order((
                episodes::air_date.asc(),
                episodes::series_title.asc(),
                episodes::episode.asc(),
                favorites::media_key.desc(),
            ))
            .load(&mut *conn)
            .map_err(|err| err.to_string())?;
        let mut seen = HashSet::new();
        Ok(rows
            .into_iter()
            .filter_map(|(episode, saved)| {
                if !seen.insert((episode.tmdb_id, episode.season, episode.episode)) {
                    return None;
                }
                let poster = format!(
                    "/api/portal/library/{}/poster",
                    urlencoding::encode(&episode.series_id)
                );
                let fallback_poster =
                    saved.filter(|value| value.starts_with("https://image.tmdb.org/t/p/"));
                Some(CalendarEpisode {
                    episode,
                    poster,
                    fallback_poster,
                })
            })
            .collect())
    }

    pub(crate) fn missing_page(
        &self,
        server: &str,
        today: NaiveDate,
        page: i64,
        resolved: bool,
    ) -> Result<(i64, Vec<EpisodeRow>), String> {
        let mut conn = self.lock()?;
        let date = today.to_string();
        let query = || {
            let filter = episodes::table
                .filter(episodes::server.eq(server))
                .filter(episodes::air_date.lt(&date))
                .into_boxed();
            if resolved {
                filter
                    .filter(episodes::available.eq(true))
                    .filter(episodes::repair_state.eq(JobState::Fulfilled.value()))
            } else {
                filter.filter(episodes::available.eq(false))
            }
        };
        let total = query()
            .count()
            .get_result(&mut *conn)
            .map_err(|err| err.to_string())?;
        let rows = query()
            .select((
                episodes::tmdb_id,
                episodes::season,
                episodes::episode,
                episodes::series_id,
                episodes::series_title,
                episodes::episode_title,
                episodes::air_date,
                episodes::available,
                episodes::repair_state,
            ))
            .order((
                episodes::air_date.desc(),
                episodes::series_title.asc(),
                episodes::episode.asc(),
            ))
            .limit(30)
            .offset((page - 1) * 30)
            .load(&mut *conn)
            .map_err(|err| err.to_string())?;
        Ok((total, rows))
    }

    pub(crate) fn repair_targets(
        &self,
        server: &str,
        today: NaiveDate,
        automatic: bool,
        freshness: i64,
    ) -> Result<Vec<RepairTarget>, String> {
        let mut conn = self.lock()?;
        let rows = episodes::table
            .filter(episodes::server.eq(server))
            .filter(episodes::available.eq(false))
            .filter(episodes::air_date.lt(today.to_string()))
            .into_boxed();
        let rows = if automatic {
            rows.filter(
                episodes::repair_state
                    .eq(JobState::Queued.value())
                    .or(episodes::repair_state
                        .eq("")
                        .and(episodes::checked_at.ge(freshness))),
            )
        } else {
            rows.filter(episodes::repair_state.eq(JobState::Queued.value()))
        };
        rows.select((episodes::tmdb_id, episodes::season, episodes::series_id))
            .distinct()
            .order((episodes::tmdb_id, episodes::season))
            .limit(8)
            .load(&mut *conn)
            .map_err(|err| err.to_string())
    }

    pub(crate) fn submitted_repairs(&self, server: &str) -> Result<Vec<RepairTarget>, String> {
        let mut conn = self.lock()?;
        episodes::table
            .filter(episodes::server.eq(server))
            .filter(episodes::available.eq(false))
            .filter(episodes::repair_state.eq(JobState::Submitted.value()))
            .group_by((episodes::tmdb_id, episodes::season, episodes::series_id))
            .select((episodes::tmdb_id, episodes::season, episodes::series_id))
            .order(diesel::dsl::min(episodes::checked_at).asc())
            .limit(8)
            .load(&mut *conn)
            .map_err(|err| err.to_string())
    }

    pub(crate) fn confirm_repair(
        &self,
        server: &str,
        target: &RepairTarget,
        available: &HashSet<i32>,
        now: i64,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        conn.immediate_transaction(|conn| {
            let rows = || {
                episodes::table
                    .filter(episodes::server.eq(server))
                    .filter(episodes::tmdb_id.eq(target.tmdb_id))
                    .filter(episodes::season.eq(target.season))
                    .filter(episodes::series_id.eq(&target.series_id))
                    .filter(episodes::available.eq(false))
            };
            diesel::update(rows().filter(episodes::episode.eq_any(available)))
                .set((
                    episodes::available.eq(true),
                    episodes::repair_state.eq(JobState::Fulfilled.value()),
                    episodes::checked_at.eq(now),
                ))
                .execute(conn)?;
            diesel::update(rows().filter(episodes::repair_state.eq(JobState::Submitted.value())))
                .set(episodes::checked_at.eq(now))
                .execute(conn)?;
            Ok::<_, DbError>(())
        })
        .map_err(|err| err.to_string())
    }

    pub(crate) fn has_missing_episodes(
        &self,
        server: &str,
        target: &RepairTarget,
        today: NaiveDate,
    ) -> Result<bool, String> {
        let mut conn = self.lock()?;
        diesel::select(diesel::dsl::exists(
            episodes::table
                .filter(episodes::server.eq(server))
                .filter(episodes::tmdb_id.eq(target.tmdb_id))
                .filter(episodes::season.eq(target.season))
                .filter(episodes::series_id.eq(&target.series_id))
                .filter(episodes::available.eq(false))
                .filter(episodes::air_date.lt(today.to_string())),
        ))
        .get_result(&mut *conn)
        .map_err(|err| err.to_string())
    }

    pub(crate) fn mark_repair(
        &self,
        server: &str,
        target: (i64, i32),
        today: NaiveDate,
        state: JobState,
    ) -> Result<usize, String> {
        let mut conn = self.lock()?;
        diesel::update(
            episodes::table
                .filter(episodes::server.eq(server))
                .filter(episodes::tmdb_id.eq(target.0))
                .filter(episodes::season.eq(target.1))
                .filter(episodes::available.eq(false))
                .filter(episodes::air_date.lt(today.to_string())),
        )
        .set(episodes::repair_state.eq(state.value()))
        .execute(&mut *conn)
        .map_err(|err| err.to_string())
    }
}
