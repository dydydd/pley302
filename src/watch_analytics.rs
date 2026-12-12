//! Scoped viewing aggregates. Calendar buckets use the portal's UTC+8 calendar.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Days, NaiveDate};
use diesel::dsl::{count_star, sql, sum};
use diesel::prelude::*;
use diesel::sql_types::{BigInt, Text};
use serde::{Deserialize, Serialize};

use crate::admin::{Runtime, require_admin, require_local_admin};
use crate::library::Library;
use crate::portal::{ApiError, ApiResult, require_session};
use crate::schema::{viewing_regions, viewings};
use crate::series_feed::today;

const UTC_PLUS_8_MS: i64 = 28_800_000;

#[derive(Clone, Copy)]
struct Period {
    first: NaiveDate,
    days: u64,
}

impl Period {
    fn from_days(days: Option<u64>) -> ApiResult<Self> {
        let days = days.unwrap_or(30);
        if !matches!(days, 7 | 30 | 90) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "请选择 7、30 或 90 天",
            ));
        }
        Ok(Self::ending(today(), days))
    }

    fn ending(last: NaiveDate, days: u64) -> Self {
        Self {
            first: last - Days::new(days - 1),
            days,
        }
    }

    fn bounds(self) -> (i64, i64) {
        let midnight = |date: NaiveDate| {
            date.and_hms_opt(0, 0, 0)
                .expect("midnight")
                .and_utc()
                .timestamp_millis()
                - UTC_PLUS_8_MS
        };
        (
            midnight(self.first),
            midnight(self.first + Days::new(self.days)),
        )
    }
}

#[derive(Deserialize)]
struct AnalyticsQuery {
    days: Option<u64>,
    server: Option<String>,
    user_id: Option<String>,
}

#[derive(Clone, Copy, Default, Serialize)]
struct Totals {
    seconds: i64,
    sessions: i64,
}

#[derive(Serialize)]
struct DayActivity {
    date: String,
    #[serde(flatten)]
    totals: Totals,
}

#[derive(Serialize)]
struct KindActivity {
    kind: String,
    #[serde(flatten)]
    totals: Totals,
}

#[derive(Serialize)]
struct Analytics {
    days: Vec<DayActivity>,
    kinds: Vec<KindActivity>,
}

#[derive(QueryableByName, Serialize)]
struct Viewer {
    #[diesel(sql_type = Text)]
    server: String,
    #[diesel(sql_type = Text)]
    user_id: String,
    #[diesel(sql_type = Text)]
    username: String,
    #[diesel(sql_type = Text)]
    server_name: String,
}

#[derive(Serialize)]
struct RegionStat {
    country: String,
    region: String,
    viewers: i64,
    sessions: i64,
}

#[derive(Serialize)]
struct Geography {
    countries: Vec<RegionStat>,
    regions: Vec<RegionStat>,
    unlocated_sessions: i64,
    db_ip: bool,
}

impl Library {
    fn analytics(&self, period: Period, owner: Option<(&str, &str)>) -> Result<Analytics, String> {
        let mut conn = self.lock()?;
        let (start, end) = period.bounds();
        let scope = || {
            viewings::table
                .filter(viewings::started_at.ge(start))
                .filter(viewings::started_at.lt(end))
        };
        let day = || sql::<Text>("date(started_at / 1000, 'unixepoch', '+8 hours')");
        let kind = || {
            sql::<Text>(
                "CASE WHEN kind = 'Movie' THEN 'movie' WHEN kind IN ('Episode', 'Series', 'Season') OR series <> '' THEN 'tv' ELSE 'other' END",
            )
        };
        let mut daily = scope()
            .group_by(day())
            .select((day(), sum(viewings::watched), count_star()))
            .into_boxed();
        let mut kinds = scope()
            .group_by(kind())
            .select((kind(), sum(viewings::watched), count_star()))
            .into_boxed();
        if let Some((server, user)) = owner {
            let is_owner = viewings::server.eq(server).and(viewings::user_id.eq(user));
            daily = daily.filter(is_owner);
            kinds = kinds.filter(is_owner);
        }
        let daily: BTreeMap<_, _> = daily
            .load::<(String, Option<i64>, i64)>(&mut *conn)
            .map_err(|err| err.to_string())?
            .into_iter()
            .map(|(date, seconds, sessions)| {
                (
                    date,
                    Totals {
                        seconds: seconds.unwrap_or(0),
                        sessions,
                    },
                )
            })
            .collect();
        let days = (0..period.days)
            .map(|offset| {
                let date = (period.first + Days::new(offset)).to_string();
                let totals = daily.get(&date).copied().unwrap_or_default();
                DayActivity { date, totals }
            })
            .collect();
        let kinds = kinds
            .load::<(String, Option<i64>, i64)>(&mut *conn)
            .map_err(|err| err.to_string())?
            .into_iter()
            .map(|(kind, seconds, sessions)| KindActivity {
                kind,
                totals: Totals {
                    seconds: seconds.unwrap_or(0),
                    sessions,
                },
            })
            .collect();
        Ok(Analytics { days, kinds })
    }

    fn analytics_viewers(&self, start: i64) -> Result<Vec<Viewer>, String> {
        diesel::sql_query(
            "SELECT server, user_id, username, '' AS server_name FROM (
              SELECT server, user_id, username, last_at,
                ROW_NUMBER() OVER (PARTITION BY server, user_id ORDER BY (username = '') ASC, last_at DESC) AS num
              FROM viewings WHERE started_at >= ?
            ) WHERE num = 1 ORDER BY last_at DESC",
        ).bind::<BigInt, _>(start).load(&mut *self.lock()?).map_err(|err| err.to_string())
    }

    fn watch_geography(&self, period: Period, db_ip: bool) -> Result<Geography, String> {
        let (start, end) = period.bounds();
        let mut conn = self.lock()?;
        let scope = || {
            viewings::table
                .filter(viewings::started_at.ge(start))
                .filter(viewings::started_at.lt(end))
        };
        let known = || scope().inner_join(viewing_regions::table);
        let distinct_viewers =
            || sql::<BigInt>("COUNT(DISTINCT json_array(viewings.server, viewings.user_id))");
        let countries = known()
            .group_by(viewing_regions::country_code)
            .select((
                viewing_regions::country_code,
                distinct_viewers(),
                count_star(),
            ))
            .order((
                distinct_viewers().desc(),
                viewing_regions::country_code.asc(),
            ))
            .load::<(String, i64, i64)>(&mut *conn)
            .map_err(|err| err.to_string())?
            .into_iter()
            .map(|(country, viewers, sessions)| RegionStat {
                country,
                region: String::new(),
                viewers,
                sessions,
            })
            .collect();
        let regions = known()
            .group_by((viewing_regions::country_code, viewing_regions::region))
            .select((
                viewing_regions::country_code,
                viewing_regions::region,
                distinct_viewers(),
                count_star(),
            ))
            .order((
                distinct_viewers().desc(),
                count_star().desc(),
                viewing_regions::country_code.asc(),
                viewing_regions::region.asc(),
            ))
            .load::<(String, String, i64, i64)>(&mut *conn)
            .map_err(|err| err.to_string())?
            .into_iter()
            .map(|(country, region, viewers, sessions)| RegionStat {
                country,
                region,
                viewers,
                sessions,
            })
            .collect();
        let unlocated_sessions = scope()
            .left_join(viewing_regions::table)
            .filter(viewing_regions::viewing_key.is_null())
            .count()
            .get_result(&mut *conn)
            .map_err(|err| err.to_string())?;
        Ok(Geography {
            countries,
            regions,
            unlocated_sessions,
            db_ip,
        })
    }
}

pub(crate) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/api/portal/watch/analytics", get(portal_analytics))
        .route("/api/v1/watch/analytics", get(admin_analytics))
        .route("/api/v1/watch/viewers", get(viewers))
        .route("/api/v1/watch/geography", get(geography))
}

fn private_json(value: impl Serialize) -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(value))
}

async fn portal_analytics(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<AnalyticsQuery>,
) -> ApiResult<impl IntoResponse> {
    let user = require_session(&runtime, &headers)?;
    let period = Period::from_days(query.days)?;
    runtime
        .library()
        .analytics(period, Some((&user.server, &user.id)))
        .map(private_json)
        .map_err(ApiError::storage)
}

async fn admin_analytics(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<AnalyticsQuery>,
) -> ApiResult<impl IntoResponse> {
    require_admin(&runtime, &headers).await?;
    let period = Period::from_days(query.days)?;
    let owner = match (query.server.as_deref(), query.user_id.as_deref()) {
        (Some(server), Some(id)) if !server.is_empty() && !id.is_empty() => Some((server, id)),
        (None, None) => None,
        _ => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "请选择有效的观影用户",
            ));
        }
    };
    runtime
        .library()
        .analytics(period, owner)
        .map(private_json)
        .map_err(ApiError::storage)
}

async fn viewers(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    require_admin(&runtime, &headers).await?;
    let (start, _) = Period::ending(today(), 90).bounds();
    let mut items = runtime
        .library()
        .analytics_viewers(start)
        .map_err(ApiError::storage)?;
    let config = runtime.config();
    for item in &mut items {
        if let Some(server) = config
            .emby_servers
            .iter()
            .find(|server| server.host.trim_end_matches('/') == item.server)
        {
            item.server_name = server.name.clone();
        }
    }
    Ok(private_json(items))
}

async fn geography(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(query): Query<AnalyticsQuery>,
) -> ApiResult<impl IntoResponse> {
    require_local_admin(&runtime, &headers)?;
    let period = Period::from_days(query.days)?;
    let db_ip = runtime.geoip().is_some_and(|db| db.db_ip());
    runtime
        .library()
        .watch_geography(period, db_ip)
        .map(private_json)
        .map_err(ApiError::storage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portal_store::Viewing;
    use crate::watch::WatchStore;

    fn event(key: &str, user: &str, when: i64, kind: &str, watched: i32) -> Viewing {
        Viewing {
            key: key.into(),
            server: "media".into(),
            user_id: user.into(),
            username: user.into(),
            item_id: "test-item".into(),
            title: String::new(),
            series: String::new(),
            kind: kind.into(),
            started_at: when,
            last_at: when,
            watched,
            position_ticks: 0,
            paused: false,
            stopped: false,
            user_agent: String::new(),
            playback_device: String::new(),
        }
    }

    #[test]
    fn activity_uses_beijing_dates_and_viewer_scope() {
        let db = Library::memory(0).unwrap();
        let period = Period::ending("2026-12-02".parse().unwrap(), 7);
        let (start, end) = period.bounds();
        for (key, user, at, kind, duration) in [
            ("prior", "alice", start - 1, "Movie", 50),
            ("first", "alice", start, "Movie", 300),
            ("last", "alice", end - 1, "Episode", 900),
            ("next", "alice", end, "Movie", 500),
            ("shared-day", "bob", start, "Audio", 100),
        ] {
            db.record_viewing(event(key, user, at, kind, duration), true, None)
                .unwrap();
        }
        let personal = db.analytics(period, Some(("media", "alice"))).unwrap();
        assert_eq!(personal.days.len(), 7);
        assert_eq!(personal.days[0].date, "2026-11-26");
        assert_eq!(personal.days[0].totals.seconds, 300);
        assert_eq!(personal.days[1].totals.sessions, 0);
        assert_eq!(personal.days[6].date, "2026-12-02");
        assert_eq!(personal.days[6].totals.seconds, 900);
        assert_eq!(personal.kinds.len(), 2);
        assert_eq!(
            db.analytics(period, None).unwrap().days[0].totals.sessions,
            2
        );
    }

    #[test]
    fn geography_deduplicates_users_and_preserves_the_original_region_after_replay() {
        let db = Library::memory(0).unwrap();
        let period = Period::ending("2026-12-02".parse().unwrap(), 7);
        let (start, _) = period.bounds();
        let mut first = event("repeat", "alice", start + 1000, "Movie", 100);
        first.stopped = true;
        db.record_viewing(first, true, Some(("US".into(), "California".into())))
            .unwrap();
        db.record_viewing(
            event("repeat", "alice", start + 2000, "Episode", 0),
            true,
            Some(("US".into(), "Oregon".into())),
        )
        .unwrap();
        db.record_viewing(
            event("repeat", "alice", start + 3000, "", 0),
            false,
            Some(("CA".into(), "British Columbia".into())),
        )
        .unwrap();
        db.record_viewing(
            event("bob", "bob", start + 1000, "Movie", 0),
            true,
            Some(("US".into(), "California".into())),
        )
        .unwrap();
        db.record_viewing(event("legacy", "bob", start + 1000, "", 0), true, None)
            .unwrap();
        let geo = db.watch_geography(period, true).unwrap();
        assert_eq!(geo.countries.len(), 1);
        assert_eq!(geo.countries[0].country, "US");
        assert_eq!(geo.countries[0].viewers, 2);
        assert_eq!(geo.countries[0].sessions, 3);
        assert_eq!(geo.regions[0].region, "California");
        assert_eq!(geo.regions[0].viewers, 2);
        assert_eq!(geo.regions[1].region, "Oregon");
        assert_eq!(geo.regions[1].viewers, 1);
        assert_eq!(geo.unlocated_sessions, 1);
    }
}
