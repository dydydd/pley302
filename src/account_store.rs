use std::collections::HashMap;

use diesel::prelude::*;
use diesel::result::Error as DbError;
use serde::{Deserialize, Serialize};

use crate::library::Library;
use crate::schema::{
    account_templates as templates, media_account_expirations as expirations,
    media_administration as admin, personal_115,
};

pub(crate) const EXPIRED_MESSAGE: &str = "此媒体账号的访问期限已到，请联系管理员续期";

/// Library access for a media account or an account template.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct LibraryAccess {
    pub all_libraries: bool,
    pub library_ids: Vec<String>,
}

/// Player rules are evaluated against the incoming playback User-Agent.
#[derive(Default, Deserialize, Queryable, Serialize)]
pub(crate) struct AgentRules {
    pub allow: String,
    pub block: String,
}

impl AgentRules {
    pub(crate) fn permits(&self, agent: &str) -> bool {
        fn matches(rule: &str, agent: &str) -> bool {
            let rule = rule.trim();
            !rule.is_empty() && agent.contains(&rule.to_ascii_lowercase())
        }

        let agent = agent.to_ascii_lowercase();
        !self.block.lines().any(|rule| matches(rule, &agent))
            && (self.allow.trim().is_empty()
                || self.allow.lines().any(|rule| matches(rule, &agent)))
    }

    pub(crate) fn valid(&self) -> bool {
        [&self.allow, &self.block].into_iter().all(|rules| {
            rules.len() <= 8192
                && rules.lines().all(|line| {
                    line.trim().len() <= 256 && !line.trim().chars().any(char::is_control)
                })
        })
    }
}

/// Optional overrides of the upstream defaults or an existing account policy.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct PlaybackPermissions {
    pub remote_access: Option<bool>,
    pub playback: Option<bool>,
    pub downloads: Option<bool>,
    pub video_transcoding: Option<bool>,
    pub audio_transcoding: Option<bool>,
    pub remuxing: Option<bool>,
    pub hidden: Option<bool>,
    pub concurrent_streams: Option<u16>,
    pub remote_bitrate_kbps: Option<u32>,
}

impl PlaybackPermissions {
    pub(crate) fn valid(&self) -> bool {
        self.concurrent_streams.is_none_or(|streams| streams <= 99)
            && self
                .remote_bitrate_kbps
                .is_none_or(|bitrate| bitrate <= 1_000_000)
    }
}

#[derive(Queryable, Serialize)]
pub(crate) struct PersonalBinding {
    pub user_id: String,
    pub folder: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct TemplateDetails {
    pub name: String,
    pub valid_days: Option<i32>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub permissions: PlaybackPermissions,
    #[serde(flatten)]
    pub access: LibraryAccess,
}

#[derive(Serialize)]
pub(crate) struct AccountTemplate {
    pub id: i64,
    #[serde(flatten)]
    pub details: TemplateDetails,
}

#[derive(Queryable)]
struct TemplateRow {
    id: i64,
    name: String,
    valid_days: Option<i32>,
    all_libraries: bool,
    library_ids: String,
    permissions: String,
    note: String,
}

impl TryFrom<TemplateRow> for AccountTemplate {
    type Error = serde_json::Error;

    fn try_from(row: TemplateRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id,
            details: TemplateDetails {
                name: row.name,
                valid_days: row.valid_days,
                permissions: serde_json::from_str(&row.permissions)?,
                note: row.note,
                access: LibraryAccess {
                    all_libraries: row.all_libraries,
                    library_ids: serde_json::from_str(&row.library_ids)?,
                },
            },
        })
    }
}

impl Library {
    pub(crate) fn administration_token(&self, server: &str) -> Result<String, String> {
        let mut conn = self.lock()?;
        admin::table
            .find(server)
            .select(admin::token)
            .first::<String>(&mut *conn)
            .optional()
            .map(Option::unwrap_or_default)
            .map_err(|err| err.to_string())
    }

    pub(crate) fn set_administration_token(&self, server: &str, token: &str) -> Result<(), String> {
        let mut conn = self.lock()?;
        diesel::insert_into(admin::table)
            .values((admin::server.eq(server), admin::token.eq(token)))
            .on_conflict(admin::server)
            .do_update()
            .set(admin::token.eq(token))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn agent_rules(&self, server: &str) -> Result<AgentRules, String> {
        let mut conn = self.lock()?;
        admin::table
            .find(server)
            .select((admin::allowed_agents, admin::blocked_agents))
            .first::<AgentRules>(&mut *conn)
            .optional()
            .map(Option::unwrap_or_default)
            .map_err(|err| err.to_string())
    }

    pub(crate) fn set_agent_rules(&self, server: &str, rules: &AgentRules) -> Result<(), String> {
        let mut conn = self.lock()?;
        let fields = (
            admin::allowed_agents.eq(&rules.allow),
            admin::blocked_agents.eq(&rules.block),
        );
        diesel::insert_into(admin::table)
            .values((admin::server.eq(server), fields))
            .on_conflict(admin::server)
            .do_update()
            .set((
                admin::allowed_agents.eq(&rules.allow),
                admin::blocked_agents.eq(&rules.block),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn account_expired(
        &self,
        server: &str,
        user: &str,
        now: i64,
    ) -> Result<bool, String> {
        let mut conn = self.lock()?;
        diesel::select(diesel::dsl::exists(
            expirations::table
                .find((server, user))
                .filter(expirations::expires_at.le(now)),
        ))
        .get_result(&mut *conn)
        .map_err(|err| err.to_string())
    }

    pub(crate) fn has_expired_accounts(&self, server: &str, now: i64) -> Result<bool, String> {
        let mut conn = self.lock()?;
        diesel::select(diesel::dsl::exists(
            expirations::table
                .filter(expirations::server.eq(server))
                .filter(expirations::expires_at.le(now)),
        ))
        .get_result(&mut *conn)
        .map_err(|err| err.to_string())
    }

    pub(crate) fn account_expirations(&self, server: &str) -> Result<HashMap<String, i64>, String> {
        let mut conn = self.lock()?;
        expirations::table
            .filter(expirations::server.eq(server))
            .select((expirations::user_id, expirations::expires_at))
            .load::<(String, i64)>(&mut *conn)
            .map(|rows| rows.into_iter().collect())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn set_account_expiration(
        &self,
        server: &str,
        user: &str,
        expires: Option<i64>,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        let result = match expires {
            Some(at) => diesel::insert_into(expirations::table)
                .values((
                    expirations::server.eq(server),
                    expirations::user_id.eq(user),
                    expirations::expires_at.eq(at),
                ))
                .on_conflict((expirations::server, expirations::user_id))
                .do_update()
                .set(expirations::expires_at.eq(at))
                .execute(&mut *conn),
            None => diesel::delete(expirations::table.find((server, user))).execute(&mut *conn),
        };
        result.map(|_| ()).map_err(|err| err.to_string())
    }

    pub(crate) fn personal_binding_count(&self, server: &str) -> Result<i64, String> {
        let mut conn = self.lock()?;
        personal_115::table
            .filter(personal_115::server.eq(server))
            .count()
            .get_result(&mut *conn)
            .map_err(|err| err.to_string())
    }

    pub(crate) fn personal_bindings(&self, server: &str) -> Result<Vec<PersonalBinding>, String> {
        let mut conn = self.lock()?;
        personal_115::table
            .filter(personal_115::server.eq(server))
            .select((personal_115::user_id, personal_115::folder))
            .order(personal_115::user_id.asc())
            .load(&mut *conn)
            .map_err(|err| err.to_string())
    }

    pub(crate) fn account_templates(&self, server: &str) -> Result<Vec<AccountTemplate>, String> {
        let mut conn = self.lock()?;
        templates::table
            .filter(templates::server.eq(server))
            .order(templates::name.asc())
            .select((
                templates::id,
                templates::name,
                templates::valid_days,
                templates::all_libraries,
                templates::library_ids,
                templates::permissions,
                templates::note,
            ))
            .load::<TemplateRow>(&mut *conn)
            .map_err(|err| err.to_string())?
            .into_iter()
            .map(AccountTemplate::try_from)
            .collect::<Result<_, _>>()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn save_account_template(
        &self,
        server: &str,
        id: Option<i64>,
        input: &TemplateDetails,
    ) -> Result<usize, DbError> {
        let mut conn = self
            .lock()
            .map_err(|err| DbError::QueryBuilderError(err.into()))?;
        let ids = serde_json::to_string(&input.access.library_ids)
            .map_err(|err| DbError::SerializationError(Box::new(err)))?;
        let permissions = serde_json::to_string(&input.permissions)
            .map_err(|err| DbError::SerializationError(Box::new(err)))?;
        let fields = (
            templates::name.eq(&input.name),
            templates::valid_days.eq(input.valid_days),
            templates::all_libraries.eq(input.access.all_libraries),
            templates::library_ids.eq(&ids),
            templates::permissions.eq(permissions),
            templates::note.eq(&input.note),
        );
        match id {
            Some(id) => diesel::update(
                templates::table
                    .find(id)
                    .filter(templates::server.eq(server)),
            )
            .set(fields)
            .execute(&mut *conn),
            None => diesel::insert_into(templates::table)
                .values((templates::server.eq(server), fields))
                .execute(&mut *conn),
        }
    }

    pub(crate) fn remove_account_template(&self, server: &str, id: i64) -> Result<usize, String> {
        let mut conn = self.lock()?;
        diesel::delete(
            templates::table
                .find(id)
                .filter(templates::server.eq(server)),
        )
        .execute(&mut *conn)
        .map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_templates_keep_upstream_defaults_and_can_gain_new_permissions() {
        let db = Library::memory(0).unwrap();
        {
            let mut conn = db.lock().unwrap();
            diesel::sql_query("INSERT INTO account_templates (server, name, valid_days, all_libraries, library_ids) VALUES ('a', 'Legacy', 7, 1, '[]')")
                .execute(&mut *conn).unwrap();
        }
        let mut template = db.account_templates("a").unwrap().remove(0);
        assert_eq!(template.details.valid_days, Some(7));
        assert!(template.details.access.all_libraries);
        assert_eq!(template.details.permissions.downloads, None);
        template.details.permissions.downloads = Some(false);
        template.details.permissions.concurrent_streams = Some(2);
        db.save_account_template("a", Some(template.id), &template.details)
            .unwrap();
        let saved = db.account_templates("a").unwrap().remove(0);
        assert_eq!(saved.details.permissions.downloads, Some(false));
        assert_eq!(saved.details.permissions.concurrent_streams, Some(2));
    }

    #[test]
    fn playback_rules_match_fragments_and_block_takes_priority() {
        let rules = AgentRules {
            allow: " Infuse\nSenPlayer\n".into(),
            block: " Test Edition \n".into(),
        };
        assert!(rules.valid());
        assert!(rules.permits("SenPlayer/2"));
        assert!(!rules.permits("infuse test edition"));
        assert!(!rules.permits(""));
        assert!(AgentRules::default().permits(""));
    }

    #[test]
    fn updating_player_rules_preserves_the_key_and_renewal_is_owner_scoped() {
        let db = Library::memory(0).unwrap();
        let rules = AgentRules {
            allow: "Infuse".into(),
            block: String::new(),
        };
        db.set_administration_token("a", "fake-fixture-key")
            .unwrap();
        db.set_agent_rules("a", &rules).unwrap();
        assert_eq!(db.administration_token("a").unwrap(), "fake-fixture-key");
        db.set_administration_token("a", "").unwrap();
        assert_eq!(db.agent_rules("a").unwrap().allow, "Infuse");
        assert!(db.agent_rules("b").unwrap().allow.is_empty());

        db.set_account_expiration("a", "alice", Some(10)).unwrap();
        assert!(!db.account_expired("a", "alice", 9).unwrap());
        assert!(db.account_expired("a", "alice", 10).unwrap());
        assert!(!db.account_expired("b", "alice", 10).unwrap());
        db.set_account_expiration("a", "alice", None).unwrap();
        assert!(!db.has_expired_accounts("a", 10).unwrap());
    }
}
