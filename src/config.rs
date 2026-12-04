//! The configuration file: one entry per media server, the 115
//! account, and the cache knobs.

use std::collections::HashSet;
use std::io::Write;
use std::net::IpAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use url::Url;

pub const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";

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
    pub geoip_database: String,
    pub trusted_proxies: Vec<IpAddr>,
    pub url_reuse_seconds: u64,
    pub url_share_limit: usize,
    pub mediasources_cache_ttl: u64,
    pub max_cache_entries: usize,
    pub rewrite_cors_js: bool,
    pub verify_redirect: bool,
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
            geoip_database: String::new(),
            trusted_proxies: Vec::new(),
            url_reuse_seconds: 60,
            url_share_limit: 2,
            mediasources_cache_ttl: 3600,
            max_cache_entries: 4096,
            rewrite_cors_js: true,
            verify_redirect: false,
            log_level: "info".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct P115 {
    pub cookie: String,
    pub user_agent: String,
    /// Seconds; YAML may write it as `20` or `20.0`, so it stays a float.
    pub timeout: f64,
}

impl Default for P115 {
    fn default() -> Self {
        Self {
            cookie: String::new(),
            user_agent: DEFAULT_UA.into(),
            timeout: 20.0,
        }
    }
}

impl P115 {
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
            return Err("115 播放目录 ID 必须是数字（0 代表根目录）".into());
        }
        Ok(format!("{source}:{destination}:{cid}"))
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

/// The upstream API and playback protocol selected for a proxy line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaServerKind {
    Emby,
    Jellyfin,
    /// A retired configuration entry, kept visible so an administrator can replace it.
    #[serde(rename = "pley")]
    RetiredPley,
}

impl MediaServerKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Emby => "Emby",
            Self::Jellyfin => "Jellyfin",
            Self::RetiredPley => "Pley",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaServer {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<MediaServerKind>,
    pub host: String,
    pub public_address: String,
    pub proxy_port: u16,
    pub switch: bool,
    pub filepath_mapping: String,
    pub local_filepath: String,
    pub direct_path: String,
    pub library_roots: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub portal_admins: Vec<String>,
    /// An empty value explicitly clears any management key saved before this field existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub management_api_key: Option<String>,
}

impl Default for MediaServer {
    fn default() -> Self {
        Self {
            name: "emby".into(),
            kind: None,
            host: "http://127.0.0.1:8096".into(),
            public_address: String::new(),
            proxy_port: 8098,
            switch: true,
            filepath_mapping: String::new(),
            local_filepath: String::new(),
            direct_path: String::new(),
            library_roots: String::new(),
            portal_admins: Vec::new(),
            management_api_key: None,
        }
    }
}

/// MoviePilot v3 dispatch settings for approved media requests and missing episodes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaAutomation {
    pub moviepilot_url: String,
    pub moviepilot_key: String,
}

impl MediaAutomation {
    pub fn check(&self) -> Result<(), String> {
        if self.moviepilot_url.trim().is_empty() {
            return Ok(());
        }
        let url = url::Url::parse(self.moviepilot_url.trim()).map_err(|_| "MoviePilot 地址无效")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("MoviePilot 地址须为无凭据、无查询参数的 HTTP(S) 后端地址".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: Server,
    pub tmdb_token: String,
    pub media_automation: MediaAutomation,
    pub p115: P115,
    #[serde(rename = "media_servers", alias = "emby_servers")]
    pub emby_servers: Vec<MediaServer>,
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

impl MediaServer {
    pub fn kind(&self) -> MediaServerKind {
        self.kind.unwrap_or_else(|| {
            if self.name.trim().eq_ignore_ascii_case("pley") {
                MediaServerKind::RetiredPley
            } else {
                MediaServerKind::Emby
            }
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.switch && self.kind() != MediaServerKind::RetiredPley
    }

    pub(crate) fn upstream_url(&self, path: &str) -> String {
        format!("{}{path}", self.host.trim_end_matches('/'))
    }

    pub(crate) fn upstream_base_path(&self) -> String {
        base_path(&self.host)
    }

    pub(crate) fn public_base_path(&self) -> String {
        if self.public_address.is_empty() {
            self.upstream_base_path()
        } else {
            base_path(&self.public_address)
        }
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
        let text = format!("# written by the Yingdu admin panel\n{body}");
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
        self.media_automation.check()?;
        if normalize_username(&self.server.admin_username).is_none() {
            return Err("本地管理员用户名无效".into());
        }
        for item in &self.emby_servers {
            if item.kind() == MediaServerKind::RetiredPley {
                continue;
            }
            if !(item.host.starts_with("http://") || item.host.starts_with("https://")) {
                return Err(format!("{}: host 要以 http:// 或 https:// 开头", item.name));
            }
            if item.proxy_port == 0 {
                return Err(format!("{}: 端口不合法", item.name));
            }
            let mut admins = HashSet::new();
            for name in &item.portal_admins {
                if normalize_username(name).is_none() || !admins.insert(name.trim()) {
                    return Err(format!("{}: 面板管理员用户名无效或重复", item.name));
                }
            }
        }
        let mut ports = HashSet::new();
        if self.enabled().any(|item| !ports.insert(item.proxy_port)) {
            return Err("两台启用中的服务器用了同一个反代端口".into());
        }
        Ok(())
    }

    pub fn enabled(&self) -> impl Iterator<Item = &MediaServer> {
        self.emby_servers.iter().filter(|item| item.is_enabled())
    }
}

fn base_path(address: &str) -> String {
    Url::parse(address)
        .map(|url| url.path().trim_end_matches('/').to_owned())
        .unwrap_or_default()
}

/// Environment variable names from before the rename are accepted during upgrades.
pub fn env_setting(name: &str) -> Option<String> {
    ["YINGDU", "PLEY302"].into_iter().find_map(|prefix| {
        std::env::var(format!("{prefix}_{name}"))
            .ok()
            .filter(|value| !value.trim().is_empty())
    })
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
    fn reads_legacy_servers_and_keeps_retired_pley_disabled() {
        let config: Config = serde_yaml::from_str(
            r#"
server:
  file_id_cache_file: /data/existing.sqlite3
emby_servers:
  - name: pley
    host: http://old.example
    proxy_port: 8098
  - name: Existing Emby
    host: http://emby.example
    proxy_port: 8098
    management_api_key: fixture-key
  - name: New Jellyfin
    kind: jellyfin
    host: http://jellyfin.example/jellyfin
    proxy_port: 8099
"#,
        )
        .unwrap();
        config.check().unwrap();
        assert_eq!(config.emby_servers[0].kind(), MediaServerKind::RetiredPley);
        assert_eq!(
            config.enabled().map(MediaServer::kind).collect::<Vec<_>>(),
            [MediaServerKind::Emby, MediaServerKind::Jellyfin],
        );
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(yaml.contains("media_servers:"));
        let restored: Config = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(restored.server.file_id_cache_file, "/data/existing.sqlite3");
        assert_eq!(
            restored.emby_servers[1].management_api_key.as_deref(),
            Some("fixture-key")
        );
        assert_eq!(restored.emby_servers[2].upstream_base_path(), "/jellyfin");
        assert_eq!(restored.enabled().count(), 2);
    }

    #[test]
    fn legacy_shared_and_assigned_playback_settings_are_ignored() {
        let config: Config = serde_yaml::from_str(
            r#"
p115:
  cookie: UID=1_A1_test
  rapid_upload: { enabled: true, cookie: old-shared }
emby_servers:
  - user_115_by_name: { alice: { cookie: old-assigned } }
    user_115: { uid-bob: { cookie: old-assigned } }
"#,
        )
        .unwrap();
        config.check().unwrap();
        assert_eq!(config.p115.cookie, "UID=1_A1_test");
        let saved = serde_yaml::to_string(&config).unwrap();
        assert!(!saved.contains("rapid_upload"));
        assert!(!saved.contains("user_115"));
        assert!(!saved.contains("old-"));
    }
}
