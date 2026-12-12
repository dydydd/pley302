use std::path::{Path, PathBuf};

use diesel::connection::SimpleConnection;
use diesel::prelude::*;

use crate::config::{Config, DEFAULT_DATABASE, env_setting};
use crate::library::Library;
use crate::schema::settings;

const SETTINGS_ID: i32 = 1;

impl Library {
    /// Read the settings already stored in this database.
    pub fn settings(&self) -> Result<Option<Config>, String> {
        let mut conn = self.lock()?;
        let stored = settings::table
            .find(SETTINGS_ID)
            .select(settings::config)
            .first::<String>(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        let mut config: Config =
            serde_json::from_str(&stored).map_err(|_| "SQLite 中的设置格式无效")?;
        config.check()?;
        if config.server.migrate_admin_password()? {
            conn.batch_execute("PRAGMA secure_delete = ON;")
                .map_err(|err| err.to_string())?;
            let updated = diesel::update(
                settings::table
                    .find(SETTINGS_ID)
                    .filter(settings::config.eq(&stored)),
            )
            .set((
                settings::config.eq(encode(&config)?),
                settings::configured.eq(config.server.has_admin()),
            ))
            .execute(&mut *conn)
            .map_err(|err| err.to_string())?;
            if updated == 0 {
                return Err("设置已被另一个进程修改，请重试启动".into());
            }
        }
        Ok(Some(config))
    }

    pub(crate) fn initialize_settings(&self, config: &Config) -> Result<(), String> {
        let stored = encode(config)?;
        let mut conn = self.lock()?;
        diesel::insert_into(settings::table)
            .values((
                settings::id.eq(SETTINGS_ID),
                settings::config.eq(stored),
                settings::configured.eq(config.server.has_admin()),
            ))
            .on_conflict(settings::id)
            .do_nothing()
            .execute(&mut *conn)
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub(crate) fn complete_setup(&self, config: &Config) -> Result<bool, String> {
        let stored = encode(config)?;
        let mut conn = self.lock()?;
        diesel::update(
            settings::table
                .find(SETTINGS_ID)
                .filter(settings::configured.eq(false)),
        )
        .set((settings::config.eq(stored), settings::configured.eq(true)))
        .execute(&mut *conn)
        .map(|rows| rows == 1)
        .map_err(|err| err.to_string())
    }

    pub(crate) fn save_settings(&self, config: &Config) -> Result<(), String> {
        let stored = encode(config)?;
        let mut conn = self.lock()?;
        conn.immediate_transaction(|conn| {
            let rows = diesel::update(
                settings::table
                    .find(SETTINGS_ID)
                    .filter(settings::configured.eq(config.server.has_admin())),
            )
            .set(settings::config.eq(stored))
            .execute(conn)?;
            if rows == 0 {
                return Err(diesel::result::Error::NotFound);
            }
            Library::set_provider(conn, config.provider().as_str())?;
            Ok::<_, diesel::result::Error>(())
        })
        .map_err(|err| err.to_string())
    }
}

fn encode(config: &Config) -> Result<String, String> {
    serde_json::to_string(config).map_err(|_| "无法编码 SQLite 设置".into())
}

pub(crate) fn open(
    database: Option<&Path>,
    legacy_path: Option<&Path>,
) -> Result<(Library, Config), String> {
    let primary = database_path(database.unwrap_or(Path::new(DEFAULT_DATABASE)))?;
    // Read the selected database first so a leftover YAML cannot override migrated settings.
    let mut library = None;
    if primary.exists() {
        let db = Library::open(&primary, 0)?;
        if let Some(config) = db.settings()? {
            return loaded(db, config, &primary);
        }
        library = Some(db);
    }

    let legacy = Config::load_legacy(legacy_path.unwrap_or(Path::new("config.yaml")))?;
    let path = if let Some(config) = &legacy {
        let legacy_database = config.server.file_id_cache_file.as_str();
        let legacy_database = database_path(Path::new(legacy_database))?;
        if database.is_some() && primary != legacy_database {
            return Err(format!(
                "旧配置使用数据库 {}，请将 YINGDU_DATABASE 指向该数据库以导入设置",
                legacy_database.display()
            ));
        }
        legacy_database
    } else {
        primary.clone()
    };
    let db = match library {
        Some(db) if path == primary => db,
        _ => Library::open(&path, 0)?,
    };
    if let Some(config) = db.settings()? {
        return loaded(db, config, &path);
    }

    let mut initial = legacy.unwrap_or_default();
    initial.server.file_id_cache_file = path.to_string_lossy().into_owned();
    initial.check()?;
    initial.server.migrate_admin_password()?;
    db.initialize_settings(&initial)?;
    let config = db.settings()?.ok_or("无法读取初始化设置")?;
    loaded(db, config, &path)
}

fn database_path(path: &Path) -> Result<PathBuf, String> {
    let path = if path.as_os_str().is_empty() {
        Path::new(DEFAULT_DATABASE)
    } else {
        path
    };
    if path == Path::new(":memory:") {
        return Err("请为映渡指定可持久化的 SQLite 文件".into());
    }
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::path::absolute(path).map_err(|err| err.to_string())
        }
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

fn loaded(db: Library, mut config: Config, path: &Path) -> Result<(Library, Config), String> {
    if !config.server.has_admin()
        && let Some(port) = env_setting("ADMIN_PORT")
    {
        config.server.admin_port = port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or("YINGDU_ADMIN_PORT 须为 1 至 65535 的整数")?;
    }
    config.server.file_id_cache_file = path.to_string_lossy().into_owned();
    db.set_ttl(config.server.file_id_ttl);
    Ok((db, config))
}
