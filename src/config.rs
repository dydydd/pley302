//! The configuration file: one entry per Emby-compatible server, the 115
//! account, and the cache knobs.

use std::path::Path;

use serde::{Deserialize, Serialize};

pub const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    pub host: String,
    pub admin_port: u16,
    pub admin_token: String,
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
}

impl Default for P115 {
    fn default() -> Self {
        Self {
            cookie: String::new(),
            user_agent: DEFAULT_UA.into(),
            api: "web".into(),
            timeout: 20.0,
        }
    }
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
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: Server,
    pub p115: P115,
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
        std::fs::write(&temporary, text).map_err(|err| err.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&temporary, path).map_err(|err| err.to_string())
    }

    pub fn check(&self) -> Result<(), String> {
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
