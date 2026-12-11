//! The configuration file: one entry per Emby-compatible server, the selected
//! cloud drive account, and the cache knobs.

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";

/// Only one drive is active at a time: keep both configurations so switching
/// back and forth does not ask the user to paste the credentials again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    #[serde(rename = "115", alias = "p115")]
    P115,
    #[serde(rename = "guangya")]
    Guangya,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::P115 => "115",
            Self::Guangya => "guangya",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    pub host: String,
    pub admin_port: u16,
    pub admin_token: String,
    pub admin_username: String,
    pub redirect_cache_ttl: u64,
    pub file_id_ttl: u64,
    /// How long a folder that turned out not to hold a path is left alone.
    pub relist_guard_seconds: u64,
    pub file_id_cache_file: String,
    pub url_reuse_seconds: u64,
    pub url_share_limit: usize,
    pub mediasources_cache_ttl: u64,
    pub max_cache_entries: usize,
    pub rewrite_cors_js: bool,
    pub verify_redirect: bool,
    pub prefetch: bool,
    pub log_level: String,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".into(),
            admin_port: 15896,
            admin_token: String::new(),
            admin_username: "admin".into(),
            redirect_cache_ttl: 900,
            file_id_ttl: 0,
            relist_guard_seconds: 30,
            file_id_cache_file: "library.sqlite3".into(),
            url_reuse_seconds: 60,
            url_share_limit: 2,
            mediasources_cache_ttl: 3600,
            max_cache_entries: 4096,
            rewrite_cors_js: true,
            verify_redirect: false,
            prefetch: true,
            log_level: "info".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct P115 {
    pub cookie: String,
    pub user_agent: String,
    pub api: String,
    /// Seconds; YAML may write it as `20` or `20.0`, so it stays a float.
    pub timeout: f64,
    pub rapid_upload: RapidUpload,
}

impl Default for P115 {
    fn default() -> Self {
        Self {
            cookie: String::new(),
            user_agent: DEFAULT_UA.into(),
            api: "web".into(),
            timeout: 20.0,
            rapid_upload: RapidUpload::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Guangya {
    /// A refresh token is enough: a fresh access token is minted on demand.
    pub refresh_token: String,
    /// Optional shortcut for an access token that has not expired yet.
    pub access_token: String,
    pub client_id: String,
    pub user_agent: String,
    pub api: String,
    pub account_api: String,
    pub timeout: f64,
}

impl Default for Guangya {
    fn default() -> Self {
        Self {
            refresh_token: String::new(),
            access_token: String::new(),
            client_id: "aMe-8VSlkrbQXpUR".into(),
            user_agent: DEFAULT_UA.into(),
            api: "https://api.guangyapan.com".into(),
            account_api: "https://account.guangyapan.com".into(),
            timeout: 20.0,
        }
    }
}

impl Guangya {
    pub(crate) fn configured(&self) -> bool {
        !self.refresh_token.trim().is_empty() || !self.access_token.trim().is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RapidUpload {
    pub enabled: bool,
    pub cookie: String,
    pub target_cid: String,
}

impl Default for RapidUpload {
    fn default() -> Self {
        Self {
            enabled: false,
            cookie: String::new(),
            target_cid: "0".into(),
        }
    }
}

impl P115 {
    pub(crate) fn rapid_upload_scope(&self) -> Result<Option<String>, String> {
        let rapid = &self.rapid_upload;
        if !rapid.enabled {
            return Ok(None);
        }
        self.copy_scope(&rapid.cookie, &rapid.target_cid).map(Some)
    }

    pub(crate) fn copy_scope(&self, cookie: &str, cid: &str) -> Result<String, String> {
        use driver115::driver::user_id_from_cookie;

        let source = user_id_from_cookie(&self.cookie)
            .ok_or_else(|| "请设置包含 UID 的 115 主号 Cookie".to_string())?;
        let destination = user_id_from_cookie(cookie)
            .ok_or_else(|| "请设置包含 UID 的 115 播放账号 Cookie".to_string())?;
        if source == destination {
            return Err("秒传需要两个不同的 115 账号".into());
        }
        let cid = cid.trim();
        if cid.is_empty() || !cid.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("小号目标目录 ID 必须是数字（0 代表根目录）".into());
        }
        Ok(format!("{source}:{destination}:{cid}"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct User115 {
    pub name: String,
    pub cookie: String,
    pub target_cid: String,
}

impl Default for User115 {
    fn default() -> Self {
        Self {
            name: String::new(),
            cookie: String::new(),
            target_cid: "0".into(),
        }
    }
}

pub(crate) fn normalize_user_id(id: &str) -> Option<String> {
    let id = id.trim();
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    let compact = id.replace('-', "");
    Some(
        if compact.len() == 32 && compact.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            compact.to_ascii_lowercase()
        } else {
            id.to_string()
        },
    )
}

pub(crate) fn normalize_username(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && name.chars().count() <= 128 && !name.chars().any(char::is_control))
        .then(|| name.to_ascii_lowercase())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EmbyServer {
    pub name: String,
    pub host: String,
    pub public_address: String,
    pub proxy_port: u16,
    pub switch: bool,
    pub filepath_mapping: String,
    pub local_filepath: String,
    pub direct_path: String,
    pub library_roots: String,
    /// Read a `.strm` file and answer with the address it names.
    pub strm_link: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub portal_admins: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_115: Option<BTreeMap<String, User115>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_115_by_name: Option<BTreeMap<String, User115>>,
}

impl Default for EmbyServer {
    fn default() -> Self {
        Self {
            name: "emby".into(),
            host: "http://127.0.0.1:8096".into(),
            public_address: String::new(),
            proxy_port: 8098,
            switch: true,
            filepath_mapping: String::new(),
            local_filepath: String::new(),
            direct_path: String::new(),
            library_roots: String::new(),
            strm_link: true,
            portal_admins: Vec::new(),
            user_115: None,
            user_115_by_name: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: Server,
    pub tmdb_token: String,
    pub provider: Provider,
    pub p115: P115,
    pub guangya: Guangya,
    pub emby_servers: Vec<EmbyServer>,
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

impl EmbyServer {
    pub(crate) fn uses_user_115(&self) -> bool {
        self.user_115.is_some() || self.user_115_by_name.is_some()
    }

    pub fn local_paths(&self) -> Vec<String> {
        lines(&self.local_filepath)
            .into_iter()
            .map(|p| p.trim_end_matches('/').to_string())
            .collect()
    }

    pub fn direct_paths(&self) -> Vec<String> {
        lines(&self.direct_path)
            .into_iter()
            .map(|p| p.trim_end_matches('/').to_string())
            .collect()
    }

    pub fn roots(&self) -> Vec<String> {
        lines(&self.library_roots)
            .into_iter()
            .map(|p| p.trim_end_matches('/').to_string())
            .collect()
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text =
            std::fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))?;
        let config: Config =
            serde_yaml::from_str(&text).map_err(|err| format!("{}: {err}", path.display()))?;
        config.check()?;
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let body = serde_yaml::to_string(self).map_err(|err| err.to_string())?;
        let text = format!("# written by the pley302 admin panel\n{body}");
        let directory = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(directory).map_err(|err| err.to_string())?;
        let temporary = directory.join(format!(".config-{}.yaml", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).map_err(|err| err.to_string())?;
        file.write_all(text.as_bytes())
            .map_err(|err| err.to_string())?;
        drop(file);
        std::fs::rename(&temporary, path).map_err(|err| err.to_string())
    }

    pub fn check(&self) -> Result<(), String> {
        if self.provider == Provider::P115 {
            self.p115.rapid_upload_scope()?;
        }
        if normalize_username(&self.server.admin_username).is_none() {
            return Err("本地管理员用户名无效".into());
        }
        if self.emby_servers.is_empty() {
            return Err("至少需要一台 Emby/Pley 服务器".into());
        }
        for item in &self.emby_servers {
            if !(item.host.starts_with("http://") || item.host.starts_with("https://")) {
                return Err(format!("{}: host 要以 http:// 或 https:// 开头", item.name));
            }
            if item.proxy_port == 0 {
                return Err(format!("{}: 端口不合法", item.name));
            }
            if self.provider == Provider::P115
                && item.uses_user_115()
                && self.server.admin_token.trim().is_empty()
            {
                return Err("配置用户 115 账号前，请设置管理令牌 server.admin_token".into());
            }
            let mut admins = HashSet::new();
            for name in &item.portal_admins {
                if normalize_username(name).is_none() || !admins.insert(name.trim()) {
                    return Err(format!("{}: 面板管理员用户名无效或重复", item.name));
                }
            }
            let mut ids = HashSet::new();
            if self.provider == Provider::P115 {
                for (id, account) in item.user_115.iter().flatten() {
                    if !normalize_user_id(id).is_some_and(|id| ids.insert(id)) {
                        return Err(format!("{}: Emby/Pley 用户 ID 无效或重复", item.name));
                    }
                    self.p115
                        .copy_scope(&account.cookie, &account.target_cid)
                        .map_err(|err| format!("{} 的用户 {id}: {err}", item.name))?;
                }
                let mut names = HashSet::new();
                for (name, account) in item.user_115_by_name.iter().flatten() {
                    if !normalize_username(name).is_some_and(|name| names.insert(name)) {
                        return Err(format!("{}: Emby/Pley 用户名无效或重复", item.name));
                    }
                    self.p115
                        .copy_scope(&account.cookie, &account.target_cid)
                        .map_err(|err| format!("{} 的用户 {name}: {err}", item.name))?;
                }
            }
        }
        let mut ports: Vec<u16> = self
            .emby_servers
            .iter()
            .filter(|item| item.switch)
            .map(|item| item.proxy_port)
            .collect();
        ports.sort_unstable();
        ports.dedup();
        let enabled = self.emby_servers.iter().filter(|item| item.switch).count();
        if ports.len() != enabled {
            return Err("两台启用中的服务器用了同一个反代端口".into());
        }
        Ok(())
    }

    pub fn enabled(&self) -> impl Iterator<Item = &EmbyServer> {
        self.emby_servers.iter().filter(|item| item.switch)
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }
}

/// Enough of the cookie to recognise it, never enough to use it.
pub fn mask_cookie(cookie: &str) -> String {
    if cookie.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = cookie
        .split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if let Some(uid) = parts
        .iter()
        .find(|part| part.to_ascii_uppercase().starts_with("UID="))
    {
        let value = uid.split_once('=').map(|(_, v)| v).unwrap_or("");
        let head = value.split('_').next().unwrap_or(value);
        return format!(
            "UID={head}…  ({} 字符, {} 段)",
            cookie.chars().count(),
            parts.len()
        );
    }
    format!(
        "已设置（{} 字符, {} 段）",
        cookie.chars().count(),
        parts.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_configuration_loads() {
        let config: Config = serde_yaml::from_str(include_str!("../config.example.yaml")).unwrap();
        assert_eq!(config.provider(), Provider::P115);
        config.check().unwrap();
        assert_eq!(
            serde_yaml::to_string(&Provider::Guangya).unwrap().trim(),
            "guangya"
        );
    }
}
