use diesel::dsl::sum;
use diesel::prelude::*;
use serde::Serialize;

use crate::library::Library;
use crate::schema::{assigned_115_folders, personal_115, viewings};

#[derive(Clone, PartialEq, Eq, Queryable, Selectable)]
#[diesel(table_name = personal_115)]
pub(crate) struct Personal115 {
    pub cookie: String,
    pub cid: String,
    pub folder: String,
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

    pub(crate) fn has_personal_accounts(&self, server: &str) -> bool {
        self.lock().ok().is_some_and(|mut conn| {
            personal_115::table
                .filter(personal_115::server.eq(server))
                .select(personal_115::user_id)
                .first::<String>(&mut *conn)
                .is_ok()
        })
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

    pub(crate) fn assigned_folder(
        &self,
        server: &str,
        user: &str,
        scope: &str,
    ) -> Result<Option<(String, String)>, String> {
        use assigned_115_folders as folders;
        let mut conn = self.lock()?;
        folders::table
            .find((server, user, scope))
            .select((folders::cid, folders::name))
            .first(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn save_assigned_folder(
        &self,
        server: &str,
        user: &str,
        scope: &str,
        cid: &str,
        name: &str,
    ) -> Result<(), String> {
        use assigned_115_folders as folders;
        let mut conn = self.lock()?;
        diesel::replace_into(folders::table)
            .values((
                folders::server.eq(server),
                folders::user_id.eq(user),
                folders::scope.eq(scope),
                folders::cid.eq(cid),
                folders::name.eq(name),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn known_viewing(&self, key: &str) -> bool {
        self.lock().ok().is_some_and(|mut conn| {
            viewings::table
                .find(key)
                .select(viewings::key)
                .first::<String>(&mut *conn)
                .is_ok()
        })
    }

    pub(crate) fn record_viewing(&self, mut event: Viewing, started: bool) -> Result<(), String> {
        let mut conn = self.lock()?;
        conn.transaction::<_, diesel::result::Error, _>(|conn| {
            let previous = viewings::table
                .find(&event.key)
                .select(Viewing::as_select())
                .first::<Viewing>(conn)
                .optional()?;
            if let Some(previous) = previous {
                if event.last_at <= previous.last_at || (previous.stopped && !started) {
                    return Ok(());
                }
                if previous.stopped && started {
                    diesel::update(viewings::table.find(&event.key))
                        .set(viewings::key.eq(format!("{}-{}", event.key, previous.started_at)))
                        .execute(conn)?;
                    diesel::insert_into(viewings::table)
                        .values(&event)
                        .execute(conn)?;
                    return Ok(());
                }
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
            }
            diesel::replace_into(viewings::table)
                .values(&event)
                .execute(conn)?;
            Ok(())
        })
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
                        .and(viewings::started_at.ge(crate::watch::now_ms() - 8 * 86_400_000)),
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
        }
    }

    #[test]
    fn watch_totals_are_owner_scoped_and_ignore_pauses_backward_seeks_and_duplicate_stops() {
        let db = Library::memory(0).unwrap();
        db.record_viewing(event("alice", 1_000, 0, false, false), true)
            .unwrap();
        db.record_viewing(event("alice", 11_000, 10, true, false), false)
            .unwrap();
        db.record_viewing(event("alice", 51_000, 10, false, false), false)
            .unwrap();
        db.record_viewing(event("alice", 61_000, 1, false, false), false)
            .unwrap();
        db.record_viewing(event("alice", 71_000, 11, false, true), false)
            .unwrap();
        db.record_viewing(event("alice", 81_000, 21, false, true), false)
            .unwrap();
        db.record_viewing(event("bob", 1_000, 0, false, false), true)
            .unwrap();
        db.record_viewing(event("bob", 31_000, 30, false, true), false)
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
