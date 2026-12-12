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
    pub revision: String,
    pub service_scope: String,
}

impl PersonalGuangya {
    pub(crate) fn new_revision() -> Result<String, String> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|err| err.to_string())?;
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    pub(crate) fn has_folder(&self) -> bool {
        !self.folder_id.trim().is_empty() || !self.folder_name.trim().is_empty()
    }
}

/// An authenticated media user in the namespace of a configured upstream.
#[derive(Clone, Copy)]
pub(crate) struct GuangyaOwner<'a> {
    pub server: &'a str,
    pub user_id: &'a str,
}

impl<'a> GuangyaOwner<'a> {
    fn key(self) -> (&'a str, &'a str) {
        (self.server, self.user_id)
    }
}

/// A copy mapping valid for one binding revision and one source drive account.
#[derive(Clone, Copy)]
pub(crate) struct GuangyaCopy<'a> {
    pub owner: GuangyaOwner<'a>,
    pub revision: &'a str,
    pub source_scope: &'a str,
    pub source_id: &'a str,
}

impl<'a> GuangyaCopy<'a> {
    fn key(self) -> (&'a str, &'a str, &'a str, &'a str, &'a str) {
        (
            self.owner.server,
            self.owner.user_id,
            self.revision,
            self.source_scope,
            self.source_id,
        )
    }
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
        owner: GuangyaOwner<'_>,
    ) -> Result<Option<PersonalGuangya>, String> {
        guangya_accounts::table
            .find(owner.key())
            .select(PersonalGuangya::as_select())
            .first(&mut *self.lock()?)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn personal_guangya_owners(
        &self,
        service_scope: &str,
    ) -> Result<Vec<(String, String)>, String> {
        guangya_accounts::table
            .filter(guangya_accounts::service_scope.eq(service_scope))
            .select((guangya_accounts::server, guangya_accounts::user_id))
            .load(&mut *self.lock()?)
            .map_err(|err| err.to_string())
    }

    pub(crate) fn personal_guangya_binding_count(&self) -> Result<i64, String> {
        guangya_accounts::table
            .count()
            .get_result(&mut *self.lock()?)
            .map_err(|err| err.to_string())
    }

    /// The name, media user ID and transfer folder for the selected upstream.
    pub(crate) fn personal_guangya_bindings(
        &self,
        server: &str,
        service_scope: &str,
    ) -> Result<Vec<(String, String, String)>, String> {
        guangya_accounts::table
            .filter(guangya_accounts::server.eq(server))
            .filter(guangya_accounts::service_scope.eq(service_scope))
            .select((
                guangya_accounts::username,
                guangya_accounts::user_id,
                guangya_accounts::folder_name,
            ))
            .load(&mut *self.lock()?)
            .map_err(|err| err.to_string())
    }

    pub(crate) fn save_personal_guangya(
        &self,
        owner: GuangyaOwner<'_>,
        username: &str,
        previous_revision: Option<&str>,
        account: &PersonalGuangya,
    ) -> Result<bool, String> {
        self.lock()?
            .immediate_transaction(|conn| {
                let found = guangya_accounts::table
                    .find(owner.key())
                    .select(guangya_accounts::revision)
                    .first::<String>(conn)
                    .optional()?;
                if found.as_deref() != previous_revision {
                    return Ok(false);
                }
                diesel::replace_into(guangya_accounts::table)
                    .values((
                        guangya_accounts::server.eq(owner.server),
                        guangya_accounts::user_id.eq(owner.user_id),
                        guangya_accounts::username.eq(username),
                        guangya_accounts::access_token.eq(&account.access_token),
                        guangya_accounts::refresh_token.eq(&account.refresh_token),
                        guangya_accounts::folder_id.eq(&account.folder_id),
                        guangya_accounts::folder_name.eq(&account.folder_name),
                        guangya_accounts::updated_at.eq(account.updated_at),
                        guangya_accounts::revision.eq(&account.revision),
                        guangya_accounts::service_scope.eq(&account.service_scope),
                    ))
                    .execute(conn)?;
                Self::remove_guangya_copies(conn, owner)?;
                Ok::<_, diesel::result::Error>(true)
            })
            .map_err(|err| err.to_string())
    }

    pub(crate) fn move_guangya_folder(
        &self,
        owner: GuangyaOwner<'_>,
        previous_revision: &str,
        folder: (&str, &str),
    ) -> Result<bool, String> {
        let revision = PersonalGuangya::new_revision()?;
        self.lock()?
            .immediate_transaction(|conn| {
                let updated = diesel::update(
                    guangya_accounts::table
                        .find(owner.key())
                        .filter(guangya_accounts::revision.eq(previous_revision)),
                )
                .set((
                    guangya_accounts::folder_id.eq(folder.0),
                    guangya_accounts::folder_name.eq(folder.1),
                    guangya_accounts::revision.eq(&revision),
                    guangya_accounts::updated_at.eq(watch::now_ms()),
                ))
                .execute(conn)?;
                if updated > 0 {
                    Self::remove_guangya_copies(conn, owner)?;
                }
                Ok::<_, diesel::result::Error>(updated > 0)
            })
            .map_err(|err| err.to_string())
    }

    pub(crate) fn update_personal_guangya_tokens(
        &self,
        owner: GuangyaOwner<'_>,
        revision: &str,
        previous_refresh: &str,
        tokens: (&str, &str),
    ) -> Result<bool, String> {
        diesel::update(
            guangya_accounts::table
                .find(owner.key())
                .filter(guangya_accounts::revision.eq(revision))
                .filter(guangya_accounts::refresh_token.eq(previous_refresh)),
        )
        .set((
            guangya_accounts::access_token.eq(tokens.0),
            guangya_accounts::refresh_token.eq(tokens.1),
        ))
        .execute(&mut *self.lock()?)
        .map(|rows| rows == 1)
        .map_err(|err| err.to_string())
    }

    pub(crate) fn remove_personal_guangya(&self, owner: GuangyaOwner<'_>) -> Result<(), String> {
        self.lock()?
            .immediate_transaction(|conn| {
                Self::remove_guangya_copies(conn, owner)?;
                diesel::delete(guangya_accounts::table.find(owner.key())).execute(conn)?;
                Ok::<_, diesel::result::Error>(())
            })
            .map_err(|err| err.to_string())
    }

    fn remove_guangya_copies(
        conn: &mut SqliteConnection,
        owner: GuangyaOwner<'_>,
    ) -> QueryResult<usize> {
        diesel::delete(
            guangya_copies::table
                .filter(guangya_copies::server.eq(owner.server))
                .filter(guangya_copies::user_id.eq(owner.user_id)),
        )
        .execute(conn)
    }

    pub(crate) fn save_guangya_copy(
        &self,
        copy: GuangyaCopy<'_>,
        target: &str,
    ) -> Result<bool, String> {
        self.lock()?
            .immediate_transaction(|conn| {
                let active = diesel::select(diesel::dsl::exists(
                    guangya_accounts::table
                        .find(copy.owner.key())
                        .filter(guangya_accounts::revision.eq(copy.revision)),
                ))
                .get_result::<bool>(conn)?;
                if !active {
                    return Ok(false);
                }
                diesel::replace_into(guangya_copies::table)
                    .values((
                        guangya_copies::server.eq(copy.owner.server),
                        guangya_copies::user_id.eq(copy.owner.user_id),
                        guangya_copies::revision.eq(copy.revision),
                        guangya_copies::source_scope.eq(copy.source_scope),
                        guangya_copies::source_id.eq(copy.source_id),
                        guangya_copies::target_id.eq(target),
                        guangya_copies::updated_at.eq(watch::now_ms()),
                    ))
                    .execute(conn)?;
                Ok::<_, diesel::result::Error>(true)
            })
            .map_err(|err| err.to_string())
    }

    pub(crate) fn guangya_copy(&self, copy: GuangyaCopy<'_>) -> Result<Option<String>, String> {
        guangya_copies::table
            .find(copy.key())
            .select(guangya_copies::target_id)
            .first(&mut *self.lock()?)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn remove_guangya_copy(
        &self,
        copy: GuangyaCopy<'_>,
        target: &str,
    ) -> Result<(), String> {
        diesel::delete(
            guangya_copies::table
                .find(copy.key())
                .filter(guangya_copies::target_id.eq(target)),
        )
        .execute(&mut *self.lock()?)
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

    use diesel::connection::SimpleConnection;
    use diesel::sql_types::BigInt;

    #[derive(QueryableByName)]
    struct RowCount {
        #[diesel(sql_type = BigInt)]
        total: i64,
    }

    #[test]
    fn migration_keeps_same_name_bindings_for_two_upstreams() {
        let mut conn = SqliteConnection::establish(":memory:").unwrap();
        conn.batch_execute(concat!(
            include_str!("../migrations/00000000000015_guangya_accounts/up.sql"),
            "CREATE TABLE pley_usernames (server TEXT, user_id TEXT, username TEXT);",
            "INSERT INTO pley_usernames VALUES ('a','user-id','user'), ('b','user-id','user');",
            "INSERT INTO guangya_accounts VALUES
              ('a','user-id','access-a','refresh-a','folder-a','A',1),
              ('b','user-id','access-b','refresh-b','folder-b','B',2);",
            "INSERT INTO guangya_copies VALUES
              ('a','user-id','source','target-a',1), ('b','user-id','source','target-b',2);",
            include_str!("../migrations/00000000000017_guangya_username/up.sql"),
            include_str!("../migrations/00000000000019_guangya_owners/up.sql"),
        ))
        .unwrap();
        for (server, folder) in [("a", "folder-a"), ("b", "folder-b")] {
            let binding = guangya_accounts::table
                .find((server, "user-id"))
                .select(PersonalGuangya::as_select())
                .first(&mut conn)
                .unwrap();
            assert_eq!(binding.folder_id, folder);
        }
        assert_eq!(
            guangya_copies::table
                .count()
                .get_result::<i64>(&mut conn)
                .unwrap(),
            0
        );
        let archive = diesel::sql_query("SELECT COUNT(*) AS total FROM guangya_legacy_copies")
            .get_result::<RowCount>(&mut conn)
            .unwrap();
        assert_eq!(archive.total, 2);
        conn.batch_execute(concat!(
            include_str!("../migrations/00000000000019_guangya_owners/down.sql"),
            include_str!("../migrations/00000000000017_guangya_username/down.sql"),
        ))
        .unwrap();
        let accounts = diesel::sql_query("SELECT COUNT(*) AS total FROM guangya_accounts")
            .get_result::<RowCount>(&mut conn)
            .unwrap();
        assert_eq!(accounts.total, 2);
    }

    #[test]
    fn ambiguous_already_migrated_owner_is_reserved_for_rebinding() {
        let mut conn = SqliteConnection::establish(":memory:").unwrap();
        conn.batch_execute(concat!(
            "CREATE TABLE guangya_accounts (
              username TEXT PRIMARY KEY, server TEXT, user_id TEXT, access_token TEXT,
              refresh_token TEXT, folder_id TEXT, folder_name TEXT, updated_at INTEGER
             );
             CREATE TABLE guangya_copies (
              username TEXT, server TEXT, user_id TEXT, source_id TEXT,
              target_id TEXT, updated_at INTEGER, PRIMARY KEY (username, source_id)
             );
             INSERT INTO guangya_accounts VALUES
               ('former','a','user-a','access-a','refresh-a','1','Old',1),
               ('current','a','user-a','access-b','refresh-b','2','New',2),
               ('other','a','user-b','access-c','refresh-c','3','Other',3);",
            include_str!("../migrations/00000000000019_guangya_owners/up.sql"),
        ))
        .unwrap();
        let active = guangya_accounts::table
            .select(guangya_accounts::user_id)
            .load::<String>(&mut conn)
            .unwrap();
        assert_eq!(active, ["user-b"]);
        let archive = diesel::sql_query("SELECT COUNT(*) AS total FROM guangya_legacy_accounts")
            .get_result::<RowCount>(&mut conn)
            .unwrap();
        assert_eq!(archive.total, 2);
    }

    #[test]
    fn rebinding_invalidates_an_older_refresh_and_copy() {
        let db = Library::memory(0).unwrap();
        let owner = GuangyaOwner {
            server: "media",
            user_id: "user",
        };
        let mut account = PersonalGuangya {
            access_token: "original-access".into(),
            refresh_token: "original-refresh".into(),
            folder_id: "folder".into(),
            folder_name: "Original".into(),
            updated_at: 1,
            revision: PersonalGuangya::new_revision().unwrap(),
            service_scope: "scope".into(),
        };
        let prior_revision = account.revision.clone();
        let old_copy = GuangyaCopy {
            owner,
            revision: &prior_revision,
            source_scope: "source",
            source_id: "file",
        };
        assert!(
            db.save_personal_guangya(owner, "user", None, &account)
                .unwrap()
        );
        assert!(db.save_guangya_copy(old_copy, "old-copy").unwrap());
        account.revision = PersonalGuangya::new_revision().unwrap();
        account.refresh_token = "replacement-refresh".into();
        assert!(
            db.save_personal_guangya(owner, "user", Some(&prior_revision), &account)
                .unwrap()
        );
        assert!(
            !db.update_personal_guangya_tokens(
                owner,
                &prior_revision,
                "original-refresh",
                ("late-access", "late-refresh")
            )
            .unwrap()
        );
        assert!(db.guangya_copy(old_copy).unwrap().is_none());
        assert!(!db.save_guangya_copy(old_copy, "late-copy").unwrap());
        assert_eq!(
            db.personal_guangya(owner).unwrap().unwrap().refresh_token,
            "replacement-refresh"
        );
    }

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
