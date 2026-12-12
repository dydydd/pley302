use std::sync::Arc;

use diesel::dsl::sum;
use diesel::prelude::*;
use serde::Serialize;

use crate::geoip::GeoIp;
use crate::library::Library;
use crate::playback::LiveDetails;
use crate::schema::{guangya_accounts, guangya_copies, personal_115, viewing_regions, viewings};
use crate::watch::{self, WatchStore};

#[derive(Clone, PartialEq, Eq, Queryable, Selectable)]
#[diesel(table_name = personal_115)]
pub(crate) struct Personal115 {
    pub cookie: String,
    pub cid: String,
    pub folder: String,
}

/// A portal user's own Guangya account and the folder their transfers land in.
#[derive(Clone, PartialEq, Eq, Queryable, Selectable)]
#[diesel(table_name = guangya_accounts)]
pub(crate) struct PersonalGuangya {
    pub access_token: String,
    pub refresh_token: String,
    pub folder_id: String,
    pub folder_name: String,
    pub updated_at: i64,
}

#[derive(Serialize, Queryable, Selectable, Insertable, AsChangeset)]
#[diesel(table_name = viewings)]
pub(crate) struct Viewing {
    #[serde(skip_serializing)]
    pub key: String,
    pub server: String,
    #[serde(skip_serializing)]
    pub user_id: String,
    pub username: String,
    pub item_id: String,
    pub title: String,
    pub series: String,
    pub kind: String,
    pub started_at: i64,
    pub last_at: i64,
    pub watched: i32,
    #[serde(skip_serializing)]
    pub position_ticks: i64,
    #[serde(skip_serializing)]
    pub paused: bool,
    #[serde(skip_serializing)]
    pub stopped: bool,
    #[serde(skip_serializing)]
    pub user_agent: String,
    #[serde(skip_serializing)]
    pub playback_device: String,
}

#[derive(Serialize)]
pub(crate) struct WatchDashboard {
    pub watched: i64,
    pub sessions: i64,
    pub viewers: i64,
    pub weekly: Vec<(i64, i32)>,
    pub recent: Vec<Viewing>,
}

impl Library {
    pub(crate) fn personal_account(
        &self,
        server: &str,
        user: &str,
    ) -> Result<Option<Personal115>, String> {
        let mut conn = self.lock()?;
        personal_115::table
            .find((server, user))
            .select(Personal115::as_select())
            .first(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn save_personal_account(
        &self,
        server: &str,
        user: &str,
        account: &Personal115,
        previous: Option<&Personal115>,
    ) -> Result<bool, String> {
        let mut conn = self.lock()?;
        let saved = if let Some(previous) = previous {
            diesel::update(
                personal_115::table
                    .find((server, user))
                    .filter(personal_115::cookie.eq(&previous.cookie))
                    .filter(personal_115::cid.eq(&previous.cid))
                    .filter(personal_115::folder.eq(&previous.folder)),
            )
            .set((
                personal_115::cid.eq(&account.cid),
                personal_115::folder.eq(&account.folder),
            ))
            .execute(&mut *conn)
        } else {
            diesel::replace_into(personal_115::table)
                .values((
                    personal_115::server.eq(server),
                    personal_115::user_id.eq(user),
                    personal_115::cookie.eq(&account.cookie),
                    personal_115::cid.eq(&account.cid),
                    personal_115::folder.eq(&account.folder),
                ))
                .execute(&mut *conn)
        };
        saved.map(|rows| rows != 0).map_err(|err| err.to_string())
    }

    pub(crate) fn remove_personal_account(&self, server: &str, user: &str) -> Result<(), String> {
        let mut conn = self.lock()?;
        diesel::delete(personal_115::table.find((server, user)))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn personal_guangya(
        &self,
        username: &str,
    ) -> Result<Option<PersonalGuangya>, String> {
        let mut conn = self.lock()?;
        guangya_accounts::table
            .find(username)
            .select((
                guangya_accounts::access_token,
                guangya_accounts::refresh_token,
                guangya_accounts::folder_id,
                guangya_accounts::folder_name,
                guangya_accounts::updated_at,
            ))
            .first::<PersonalGuangya>(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn personal_guangya_accounts(
        &self,
    ) -> Result<Vec<(String, PersonalGuangya)>, String> {
        let mut conn = self.lock()?;
        let rows = guangya_accounts::table
            .select((
                guangya_accounts::username,
                guangya_accounts::access_token,
                guangya_accounts::refresh_token,
                guangya_accounts::folder_id,
                guangya_accounts::folder_name,
                guangya_accounts::updated_at,
            ))
            .load::<(String, String, String, String, String, i64)>(&mut *conn)
            .map_err(|err| err.to_string())?;
        Ok(rows
            .into_iter()
            .map(
                |(username, access_token, refresh_token, folder_id, folder_name, updated_at)| {
                    (
                        username,
                        PersonalGuangya {
                            access_token,
                            refresh_token,
                            folder_id,
                            folder_name,
                            updated_at,
                        },
                    )
                },
            )
            .collect())
    }

    pub(crate) fn personal_guangya_binding_count(&self) -> Result<i64, String> {
        let mut conn = self.lock()?;
        guangya_accounts::table
            .count()
            .get_result(&mut *conn)
            .map_err(|err| err.to_string())
    }

    /// The name, media user id and transfer folder of each bound Guangya account.
    pub(crate) fn personal_guangya_bindings(
        &self,
    ) -> Result<Vec<(String, String, String)>, String> {
        let mut conn = self.lock()?;
        guangya_accounts::table
            .select((
                guangya_accounts::username,
                guangya_accounts::user_id,
                guangya_accounts::folder_name,
            ))
            .order(guangya_accounts::username.asc())
            .load(&mut *conn)
            .map_err(|err| err.to_string())
    }

    pub(crate) fn save_personal_guangya(
        &self,
        username: &str,
        server: &str,
        user: &str,
        account: &PersonalGuangya,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        diesel::replace_into(guangya_accounts::table)
            .values((
                guangya_accounts::username.eq(username),
                guangya_accounts::server.eq(server),
                guangya_accounts::user_id.eq(user),
                guangya_accounts::access_token.eq(&account.access_token),
                guangya_accounts::refresh_token.eq(&account.refresh_token),
                guangya_accounts::folder_id.eq(&account.folder_id),
                guangya_accounts::folder_name.eq(&account.folder_name),
                guangya_accounts::updated_at.eq(account.updated_at),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn update_personal_guangya_tokens(
        &self,
        username: &str,
        access: &str,
        refresh: &str,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        diesel::update(guangya_accounts::table.find(username))
            .set((
                guangya_accounts::access_token.eq(access),
                guangya_accounts::refresh_token.eq(refresh),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn remove_personal_guangya(&self, username: &str) -> Result<(), String> {
        let mut conn = self.lock()?;
        conn.transaction::<_, diesel::result::Error, _>(|conn| {
            diesel::delete(guangya_copies::table.filter(guangya_copies::username.eq(username)))
                .execute(conn)?;
            diesel::delete(guangya_accounts::table.find(username)).execute(conn)?;
            Ok(())
        })
        .map_err(|err| err.to_string())
    }

    pub(crate) fn save_guangya_copy(
        &self,
        username: &str,
        server: &str,
        user: &str,
        source: &str,
        target: &str,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        diesel::replace_into(guangya_copies::table)
            .values((
                guangya_copies::username.eq(username),
                guangya_copies::server.eq(server),
                guangya_copies::user_id.eq(user),
                guangya_copies::source_id.eq(source),
                guangya_copies::target_id.eq(target),
                guangya_copies::updated_at.eq(watch::now_ms()),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn guangya_copy(
        &self,
        username: &str,
        source: &str,
    ) -> Result<Option<String>, String> {
        let mut conn = self.lock()?;
        guangya_copies::table
            .find((username, source))
            .select(guangya_copies::target_id)
            .first::<String>(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn remove_guangya_copy(&self, username: &str, source: &str) -> Result<(), String> {
        let mut conn = self.lock()?;
        diesel::delete(guangya_copies::table.find((username, source)))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn watch_dashboard(
        &self,
        owner: Option<(&str, &str)>,
    ) -> Result<WatchDashboard, String> {
        let mut conn = self.lock()?;
        let mut totals = viewings::table.into_boxed();
        let mut recent = viewings::table.into_boxed();
        if let Some((server, user)) = owner {
            totals = totals.filter(viewings::server.eq(server).and(viewings::user_id.eq(user)));
            recent = recent.filter(viewings::server.eq(server).and(viewings::user_id.eq(user)));
        }
        let (watched, sessions) = totals
            .select((sum(viewings::watched), diesel::dsl::count_star()))
            .first::<(Option<i64>, i64)>(&mut *conn)
            .map_err(|err| err.to_string())?;
        let viewers = if owner.is_some() {
            i64::from(sessions > 0)
        } else {
            viewings::table
                .select((viewings::server, viewings::user_id))
                .distinct()
                .load::<(String, String)>(&mut *conn)
                .map_err(|err| err.to_string())?
                .len() as i64
        };
        let recent = recent
            .order(viewings::last_at.desc())
            .limit(100)
            .select(Viewing::as_select())
            .load(&mut *conn)
            .map_err(|err| err.to_string())?;
        let weekly = if let Some((server, user)) = owner {
            viewings::table
                .filter(
                    viewings::server
                        .eq(server)
                        .and(viewings::user_id.eq(user))
                        .and(viewings::started_at.ge(watch::now_ms() - 8 * 86_400_000)),
                )
                .select((viewings::started_at, viewings::watched))
                .load(&mut *conn)
                .map_err(|err| err.to_string())?
        } else {
            Vec::new()
        };
        Ok(WatchDashboard {
            watched: watched.unwrap_or(0),
            sessions,
            viewers,
            weekly,
            recent,
        })
    }
}

impl WatchStore for Library {
    fn known_viewing(&self, key: &str) -> bool {
        self.lock().ok().is_some_and(|mut conn| {
            viewings::table
                .find(key)
                .select(viewings::key)
                .first::<String>(&mut *conn)
                .is_ok()
        })
    }

    fn record_viewing(
        &self,
        mut event: Viewing,
        started: bool,
        region: Option<(String, String)>,
    ) -> Result<bool, String> {
        let mut conn = self.lock()?;
        conn.transaction::<_, diesel::result::Error, _>(|conn| {
            let previous = viewings::table
                .find(&event.key)
                .select(Viewing::as_select())
                .first::<Viewing>(conn)
                .optional()?;
            if let Some(previous) = previous {
                if event.last_at <= previous.last_at || (previous.stopped && !started) {
                    return Ok(false);
                }
                if previous.stopped && started {
                    let archived = format!("{}-{}", event.key, previous.started_at);
                    diesel::update(viewings::table.find(&event.key))
                        .set(viewings::key.eq(&archived))
                        .execute(conn)?;
                    diesel::update(viewing_regions::table.find(&event.key))
                        .set(viewing_regions::viewing_key.eq(archived))
                        .execute(conn)?;
                } else {
                    let elapsed = event.last_at.saturating_sub(previous.last_at);
                    let progress = event.position_ticks.saturating_sub(previous.position_ticks);
                    let seconds = if !previous.paused && elapsed <= 120_000 && progress > 0 {
                        (elapsed.min(progress / 10_000 + 2_000) / 1000) as i32
                    } else {
                        0
                    };
                    event.started_at = previous.started_at;
                    event.watched = previous.watched.saturating_add(seconds);
                    if event.title.is_empty() {
                        event.title = previous.title;
                        event.series = previous.series;
                        event.kind = previous.kind;
                    }
                    if event.username.is_empty() {
                        event.username = previous.username;
                    }
                    if event.user_agent.is_empty() {
                        event.user_agent = previous.user_agent;
                    }
                }
            }
            diesel::insert_into(viewings::table)
                .values(&event)
                .on_conflict(viewings::key)
                .do_update()
                .set(&event)
                .execute(conn)?;
            if let Some((country, region)) = region {
                diesel::insert_into(viewing_regions::table)
                    .values((
                        viewing_regions::viewing_key.eq(&event.key),
                        viewing_regions::country_code.eq(country),
                        viewing_regions::region.eq(region),
                    ))
                    .on_conflict_do_nothing()
                    .execute(conn)?;
            }
            Ok(true)
        })
        .map_err(|err| err.to_string())
    }

    fn geoip(&self) -> Option<Arc<GeoIp>> {
        self.geoip()
    }

    fn note_playback(&self, key: String, details: LiveDetails, stopped: bool) {
        self.live_playback.update(key, details, stopped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(user: &str, time: i64, seconds: i64, paused: bool, stopped: bool) -> Viewing {
        Viewing {
            key: user.into(),
            server: "test".into(),
            user_id: user.into(),
            username: user.into(),
            item_id: "1".into(),
            title: "Film".into(),
            series: String::new(),
            kind: "Movie".into(),
            started_at: time,
            last_at: time,
            watched: 0,
            position_ticks: seconds * 10_000_000,
            paused,
            stopped,
            user_agent: String::new(),
            playback_device: String::new(),
        }
    }

    #[test]
    fn watch_totals_are_owner_scoped_and_ignore_pauses_backward_seeks_and_duplicate_stops() {
        let db = Library::memory(0).unwrap();
        db.record_viewing(event("alice", 1_000, 0, false, false), true, None)
            .unwrap();
        db.record_viewing(event("alice", 11_000, 10, true, false), false, None)
            .unwrap();
        db.record_viewing(event("alice", 51_000, 10, false, false), false, None)
            .unwrap();
        db.record_viewing(event("alice", 61_000, 1, false, false), false, None)
            .unwrap();
        db.record_viewing(event("alice", 71_000, 11, false, true), false, None)
            .unwrap();
        db.record_viewing(event("alice", 81_000, 21, false, true), false, None)
            .unwrap();
        db.record_viewing(event("bob", 1_000, 0, false, false), true, None)
            .unwrap();
        db.record_viewing(event("bob", 31_000, 30, false, true), false, None)
            .unwrap();
        assert_eq!(
            db.watch_dashboard(Some(("test", "alice"))).unwrap().watched,
            20
        );
        assert_eq!(
            db.watch_dashboard(Some(("test", "bob"))).unwrap().watched,
            30
        );
        let all = db.watch_dashboard(None).unwrap();
        assert_eq!((all.watched, all.sessions, all.viewers), (50, 2, 2));
    }
}
