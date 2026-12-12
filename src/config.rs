//! Media servers, cloud-drive accounts, and runtime settings.

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use url::Url;

pub(crate) const DEFAULT_DATABASE: &str = "library.sqlite3";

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
    /// Legacy password loaded once from YAML or an older settings row.
    #[serde(skip_serializing)]
    pub admin_token: String,
    pub admin_password_hash: String,
    pub admin_api_token_hash: String,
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
            admin_password_hash: String::new(),
            admin_api_token_hash: String::new(),
            admin_username: "admin".into(),
            redirect_cache_ttl: 900,
            file_id_ttl: 0,
            relist_guard_seconds: 30,
            file_id_cache_file: DEFAULT_DATABASE.into(),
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

impl Server {
    pub(crate) fn has_admin(&self) -> bool {
        !self.admin_password_hash.is_empty() || !self.admin_token.trim().is_empty()
    }

    pub fn bind_address(&self, port: u16) -> String {
        if self.host.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{}]:{port}", self.host)
        } else {
            format!("{}:{port}", self.host)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    pub(crate) fn service_scope(&self) -> String {
        serde_json::json!([
            self.api.trim().trim_end_matches('/'),
            self.account_api.trim().trim_end_matches('/'),
            self.client_id.trim(),
        ])
        .to_string()
    }

    pub(crate) fn source_index_scope(&self) -> String {
        let credentials = serde_json::json!([
            self.service_scope(),
            self.access_token.trim(),
            self.refresh_token.trim()
        ]);
        format!("guangya:{:x}", Sha1::digest(credentials.to_string()))
    }

    pub(crate) fn configured(&self) -> bool {
        !self.refresh_token.trim().is_empty() || !self.access_token.trim().is_empty()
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaServer {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<MediaServerKind>,
    pub host: String,
    pub public_address: String,
    /// Once set, this list replaces the single address published by older releases.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playback_lines: Option<Vec<PlaybackLine>>,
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
            playback_lines: None,
            proxy_port: 8098,
            switch: true,
            filepath_mapping: String::new(),
            local_filepath: String::new(),
            direct_path: String::new(),
            library_roots: String::new(),
            strm_link: true,
            portal_admins: Vec::new(),
            management_api_key: None,
        }
    }
}

/// An address published by an administrator for clients of one media server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackLine {
    pub name: String,
    pub address: String,
    #[serde(default = "line_enabled")]
    pub enabled: bool,
}

impl PlaybackLine {
    pub(crate) fn url(address: &str) -> Option<Url> {
        let url = Url::parse(address.trim()).ok()?;
        (matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none())
        .then_some(url)
    }
}

fn line_enabled() -> bool {
    true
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
    pub provider: Provider,
    pub p115: P115,
    pub guangya: Guangya,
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

    pub(crate) fn legacy_public_url(&self) -> Option<Url> {
        self.playback_lines
            .is_none()
            .then(|| PlaybackLine::url(&self.public_address))
            .flatten()
    }

    pub(crate) fn published_lines(&self) -> Vec<(&str, Url)> {
        match &self.playback_lines {
            Some(lines) => lines
                .iter()
                .filter(|line| line.enabled)
                .filter_map(|line| Some((line.name.trim(), PlaybackLine::url(&line.address)?)))
                .collect(),
            None => self
                .legacy_public_url()
                .map(|url| (self.name.as_str(), url))
                .into_iter()
                .collect(),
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
    fn parse(path: &Path, text: &str) -> Result<Self, String> {
        let config: Config =
            serde_yaml::from_str(text).map_err(|err| format!("{}: {err}", path.display()))?;
        config.check()?;
        Ok(config)
    }

    pub(crate) fn load_legacy(path: &Path) -> Result<Option<Self>, String> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(path, &text).map(Some),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(format!("{}: {err}", path.display())),
        }
    }

    pub fn check(&self) -> Result<(), String> {
        self.media_automation.check()?;
        if normalize_username(&self.server.admin_username).is_none() {
            return Err("本地管理员用户名无效".into());
        }
        if self.server.host.trim().is_empty() || self.server.host.contains(['/', '@', '?', '#']) {
            return Err("监听地址须填写主机名或 IP 地址".into());
        }
        let mut published = HashSet::new();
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
            if let Some(lines) = &item.playback_lines {
                for line in lines {
                    let name = line.name.trim();
                    if name.is_empty()
                        || name.chars().count() > 80
                        || name.chars().any(char::is_control)
                    {
                        return Err(format!("{}: 播放线路名称须为 1 至 80 个字符", item.name));
                    }
                    let url = PlaybackLine::url(&line.address).ok_or_else(|| {
                        format!("{name}: 请填写无凭据、查询参数和片段的 HTTP(S) 接入地址")
                    })?;
                    if line.enabled
                        && item.is_enabled()
                        && !published.insert(url.as_str().trim_end_matches('/').to_owned())
                    {
                        return Err(format!("{name}: 已有启用的线路使用此接入地址"));
                    }
                }
            }
            let mut admins = HashSet::new();
            for name in &item.portal_admins {
                if normalize_username(name).is_none() || !admins.insert(name.trim()) {
                    return Err(format!("{}: 面板管理员用户名无效或重复", item.name));
                }
            }
        }
        if self
            .enabled()
            .any(|item| item.proxy_port == self.server.admin_port)
        {
            return Err("媒体代理端口不能与管理端口相同".into());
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

    pub(crate) fn source_index_scope(&self) -> String {
        match self.provider() {
            Provider::P115 => {
                let identity = driver115::driver::user_id_from_cookie(&self.p115.cookie);
                match identity {
                    Some(account) => format!("115:account:{account}"),
                    None => format!("115:cookie:{:x}", Sha1::digest(self.p115.cookie.trim())),
                }
            }
            Provider::Guangya => self.guangya.source_index_scope(),
        }
    }

    pub fn provider(&self) -> Provider {
        self.provider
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
