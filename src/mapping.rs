//! Path mapping and the `.strm` table.
//!
//! Emby reports the path it sees in its library (a mount of the cloud drive).
//! 115 only answers for its own view of the same file, so the user writes
//! `a => b` rules, applied longest prefix first.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config::MediaServer;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A path in the 115 account, resolved through the API.
    Path,
    /// A pre-minted 115 link.
    Pickcode,
    /// An address to redirect to as it is (OpenList and friends).
    Http,
    /// A path on this machine, served as bytes.
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub kind: Kind,
    pub value: String,
    pub source: String,
}

impl Target {
    pub fn needs_115(&self) -> bool {
        matches!(self.kind, Kind::Path | Kind::Pickcode)
    }
}

#[derive(Debug, Clone)]
struct Rule {
    source: String,
    target: String,
    kind: Kind,
}

fn normalise(path: &str) -> String {
    let mut text = path.replace('\\', "/");
    if !text.starts_with('/') {
        text.insert(0, '/');
    }
    while text.contains("//") {
        text = text.replace("//", "/");
    }
    text
}

fn join(target: &str, remainder: &str) -> String {
    if remainder.trim_matches('/').is_empty() {
        return target.to_string();
    }
    format!(
        "{}/{}",
        target.trim_end_matches('/'),
        remainder.trim_start_matches('/')
    )
}

fn join_url(target: &str, remainder: &str) -> String {
    let base = target.trim_end_matches('/');
    if remainder.trim_matches('/').is_empty() {
        return format!("{base}/");
    }
    let encoded: Vec<String> = remainder
        .trim_matches('/')
        .split('/')
        .map(|part| urlencoding::encode(part).into_owned())
        .collect();
    format!("{base}/{}", encoded.join("/"))
}

#[derive(Debug, Clone)]
pub struct Mapping {
    rules: Vec<Rule>,
    local: Vec<String>,
    direct: Vec<String>,
}

impl Mapping {
    pub fn new(server: &MediaServer) -> Self {
        let mut rules: Vec<Rule> = Vec::new();
        for line in server
            .filepath_mapping
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            let Some((left, right)) = line.split_once("=>") else {
                continue;
            };
            let source = normalise(left.trim()).trim_end_matches('/').to_string();
            let target = right.trim().to_string();
            if source.is_empty() || target.is_empty() {
                continue;
            }
            let lowered = target.to_ascii_lowercase();
            let kind = if lowered.starts_with("http://") || lowered.starts_with("https://") {
                Kind::Http
            } else if lowered.starts_with("pickcode:")
                || lowered.starts_with("115://")
                || lowered.starts_with("guangya:")
                || lowered.starts_with("guangya://")
                || lowered.starts_with("gyp:")
                || lowered.starts_with("gyp://")
            {
                Kind::Pickcode
            } else {
                Kind::Path
            };
            rules.push(Rule {
                source,
                target,
                kind,
            });
        }
        rules.sort_by_key(|rule| std::cmp::Reverse(rule.source.len()));
        let local: Vec<String> = server
            .local_paths()
            .into_iter()
            .map(|p| normalise(&p))
            .collect();
        let direct: Vec<String> = server
            .direct_paths()
            .into_iter()
            .map(|p| normalise(&p))
            .collect();
        Self {
            rules,
            local,
            direct,
        }
    }

    fn under(path: &str, prefix: &str) -> bool {
        path == prefix || path.starts_with(&format!("{}/", prefix.trim_end_matches('/')))
    }

    pub fn is_ignored(&self, path: &str) -> bool {
        let path = normalise(path);
        self.direct.iter().any(|prefix| Self::under(&path, prefix))
    }

    pub fn is_local(&self, path: &str) -> bool {
        let path = normalise(path);
        self.local.iter().any(|prefix| Self::under(&path, prefix))
    }

    pub fn map(&self, path: &str) -> Target {
        self.configured_target(path).unwrap_or_else(|| {
            let path = normalise(path);
            Target {
                kind: Kind::Path,
                value: path.clone(),
                source: path,
            }
        })
    }

    fn configured_target(&self, path: &str) -> Option<Target> {
        let path = normalise(path);
        for rule in &self.rules {
            let Some(remainder) = path.strip_prefix(&rule.source) else {
                continue;
            };
            if !(remainder.is_empty() || remainder.starts_with('/')) {
                continue;
            }
            return Some(match rule.kind {
                Kind::Http => Target {
                    kind: Kind::Http,
                    value: join_url(&rule.target, remainder),
                    source: path,
                },
                Kind::Pickcode => {
                    let code = rule
                        .target
                        .trim_start_matches("pickcode://")
                        .trim_start_matches("pickcode:")
                        .trim_start_matches("115://")
                        .trim_start_matches("guangya://")
                        .trim_start_matches("guangya:")
                        .trim_start_matches("gyp://")
                        .trim_start_matches("gyp:")
                        .trim_matches('/')
                        .to_string();
                    Target {
                        kind: Kind::Pickcode,
                        value: code,
                        source: path,
                    }
                }
                Kind::Path => Target {
                    kind: Kind::Path,
                    value: join(&rule.target, remainder),
                    source: path,
                },
                Kind::Local => Target {
                    kind: Kind::Local,
                    value: join(&rule.target, remainder),
                    source: path,
                },
            });
        }
        for prefix in &self.local {
            if Self::under(&path, prefix) {
                return Some(Target {
                    kind: Kind::Local,
                    value: path.clone(),
                    source: path,
                });
            }
        }
        if let Some(relative) = clouddrive_relative(&path) {
            return Some(Target {
                kind: Kind::Path,
                value: relative,
                source: path,
            });
        }
        None
    }
}

/// CloudDrive2 exposes each mounted drive under `/CloudNAS/CloudDrive/<name>`.
/// Emby reports that mount path, while the drive API expects the path below
/// the mount root. Recognise the convention when no explicit rule matches.
fn clouddrive_relative(path: &str) -> Option<String> {
    const MARKER: &str = "/clouddrive/";
    let lowered = path.to_ascii_lowercase();
    let index = lowered.find(MARKER)?;
    let rest = &path[index + MARKER.len()..];
    let (_, tail) = rest.split_once('/')?;
    (!tail.is_empty()).then(|| format!("/{tail}"))
}

/// Name -> the address a `.strm` file names, so a PlaybackInfo that carries
/// only the file name can still be turned into a path.
#[derive(Debug)]
pub struct StrmIndex {
    roots: Vec<String>,
    ttl: Duration,
    built_at: Instant,
    map: HashMap<String, PathBuf>,
    filled: bool,
    /// When off, a `.strm` path is a plain path: the file is never opened and
    /// the address it names is never handed on.
    enabled: bool,
}

impl StrmIndex {
    pub fn new(roots: &[String]) -> Self {
        Self {
            roots: roots.to_vec(),
            ttl: Duration::from_secs(120),
            built_at: Instant::now() - Duration::from_secs(3600),
            map: HashMap::new(),
            filled: false,
            enabled: true,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.map.clear();
            self.filled = false;
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn roots(&self) -> &[String] {
        &self.roots
    }

    pub fn refresh(&mut self) -> usize {
        if !self.enabled {
            self.map.clear();
            self.filled = false;
            return 0;
        }
        let mut map = HashMap::new();
        for root in &self.roots {
            let root = Path::new(root);
            if !root.is_dir() {
                continue;
            }
            let mut stack = vec![root.to_path_buf()];
            while let Some(directory) = stack.pop() {
                let Ok(entries) = std::fs::read_dir(&directory) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if !name.to_ascii_lowercase().ends_with(".strm") {
                        continue;
                    }
                    map.entry(name.to_string()).or_insert_with(|| path.clone());
                    map.entry(name.trim_end_matches(".strm").to_string())
                        .or_insert(path);
                }
            }
        }
        self.map = map;
        self.built_at = Instant::now();
        self.filled = true;
        self.map.len() / 2
    }

    pub fn locate(&mut self, name: &str) -> Option<PathBuf> {
        if !self.enabled {
            return None;
        }
        if !self.filled || self.built_at.elapsed() > self.ttl {
            self.refresh();
        }
        let base = name.rsplit('/').next().unwrap_or(name);
        self.map
            .get(base)
            .or_else(|| self.map.get(base.trim_end_matches(".strm")))
            .cloned()
    }

    /// The first meaningful line of the `.strm` file `name` points at.
    pub fn target(&mut self, name: &str) -> Option<String> {
        let path = self.locate(name)?;
        let bytes = std::fs::read(&path).ok()?;
        let text = match String::from_utf8(bytes.clone()) {
            Ok(text) => text,
            Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
        };
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
    }
}

/// A `.strm` entry resolved to what the service should do with it.
pub fn resolve_media(index: &Mutex<StrmIndex>, mapping: &Mapping, path: &str) -> Target {
    media_target(index, path, |path| Some(mapping.map(path)))
        .expect("Emby accepts unmapped 115 paths")
}

/// Jellyfin can also serve ordinary local media directly from the upstream disk.
pub(crate) fn resolve_configured_media(
    index: &Mutex<StrmIndex>,
    mapping: &Mapping,
    path: &str,
) -> Option<Target> {
    if mapping.is_ignored(path) {
        return None;
    }
    media_target(index, path, |path| {
        (!mapping.is_ignored(path))
            .then(|| mapping.configured_target(path))
            .flatten()
    })
}

fn media_target(
    index: &Mutex<StrmIndex>,
    path: &str,
    map: impl FnOnce(&str) -> Option<Target>,
) -> Option<Target> {
    let name_only = !path.trim_matches('/').contains('/');
    let media = if (path.to_ascii_lowercase().ends_with(".strm") || name_only)
        && let Ok(mut index) = index.lock()
        && let Some(inner) = index.target(path)
    {
        inner
    } else {
        path.to_owned()
    };
    let lowered = media.to_ascii_lowercase();
    if lowered.starts_with("http://") || lowered.starts_with("https://") {
        let address = media.split('|').next().unwrap_or(&media).trim();
        if let Some(file_id) = guangya_play_file(address) {
            return Some(Target {
                kind: Kind::Pickcode,
                value: file_id,
                source: path.to_string(),
            });
        }
        if let Some(inner) = self_reference(address) {
            return map(&inner);
        }
        return Some(Target {
            kind: Kind::Http,
            value: address.into(),
            source: path.to_string(),
        });
    }
    map(&media)
}

/// Existing Guangya `.strm` files often point at a local player route shaped
/// like `/playgy/<fileId>/<token>/<timestamp>/<name>`. The file id is enough to
/// resolve the same file through the configured Guangya account.
fn guangya_play_file(address: &str) -> Option<String> {
    let parsed = url::Url::parse(address).ok()?;
    let mut segments = parsed.path_segments()?;
    if segments.next()? != "playgy" {
        return None;
    }
    let file_id = segments.next()?.trim();
    (file_id.len() >= 10 && file_id.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| file_id.to_string())
}

/// Our own `/d/` or `/r/` address on a private host: resolve it here instead
/// of handing a player an address it cannot reach.
fn self_reference(address: &str) -> Option<String> {
    let parsed = url::Url::parse(address).ok()?;
    let host = parsed.host_str().unwrap_or("");
    if !private_host(host) {
        return None;
    }
    let path = parsed.path();
    let inner = path
        .strip_prefix("/d/")
        .or_else(|| path.strip_prefix("/r/"))?;
    let decoded = urlencoding::decode(inner).ok()?.into_owned();
    Some(decoded)
}

fn private_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => match ip {
            std::net::IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
            std::net::IpAddr::V6(v6) => v6.is_loopback(),
        },
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(mapping: &str) -> MediaServer {
        MediaServer {
            filepath_mapping: mapping.into(),
            ..MediaServer::default()
        }
    }

    #[test]
    fn longest_prefix_wins() {
        let mapping = Mapping::new(&server(
            "/CloudNAS/115/Media => /Media\n/CloudNAS/115/Media/4K => /Media-UHD",
        ));
        assert_eq!(
            mapping.map("/CloudNAS/115/Media/4K/x.mkv").value,
            "/Media-UHD/x.mkv"
        );
        assert_eq!(
            mapping.map("/CloudNAS/115/Media/y.mkv").value,
            "/Media/y.mkv"
        );
    }

    #[test]
    fn unmapped_path_is_used_as_is() {
        let mapping = Mapping::new(&server(""));
        let target = mapping.map("/Media/x.mkv");
        assert_eq!(target.kind, Kind::Path);
        assert_eq!(target.value, "/Media/x.mkv");
    }

    #[test]
    fn http_target_encodes_segments() {
        let mapping = Mapping::new(&server("/mnt/alist => https://ol.example.com/d/115"));
        let target = mapping.map("/mnt/alist/电影/片.mkv");
        assert_eq!(target.kind, Kind::Http);
        assert_eq!(
            target.value,
            "https://ol.example.com/d/115/%E7%94%B5%E5%BD%B1/%E7%89%87.mkv"
        );
    }

    #[test]
    fn pickcode_target() {
        let mapping = Mapping::new(&server("/mnt/pc => pickcode:abcdef123"));
        let target = mapping.map("/mnt/pc/x.mkv");
        assert_eq!(target.kind, Kind::Pickcode);
        assert_eq!(target.value, "abcdef123");
    }

    #[test]
    fn guangya_file_id_target() {
        let mapping = Mapping::new(&server("/mnt/gyp => gyp:file-123"));
        let target = mapping.map("/mnt/gyp/x.mkv");
        assert_eq!(target.kind, Kind::Pickcode);
        assert_eq!(target.value, "file-123");
    }

    #[test]
    fn local_and_ignored_prefixes() {
        let mapping = Mapping::new(&MediaServer {
            local_filepath: "/mnt/local".into(),
            direct_path: "/mnt/ignore".into(),
            ..MediaServer::default()
        });
        assert!(mapping.is_local("/mnt/local/a.mkv"));
        assert!(mapping.is_ignored("/mnt/ignore/b.mkv"));
        assert!(!mapping.is_ignored("/mnt/ignored/b.mkv"));
        assert_eq!(mapping.map("/mnt/local/a.mkv").kind, Kind::Local);
    }

    #[test]
    fn mapping_onto_the_drive_root() {
        let mapping = Mapping::new(&server("/CloudNAS/115 => /"));
        assert_eq!(
            mapping.map("/CloudNAS/115/媒体库/片.mkv").value,
            "/媒体库/片.mkv"
        );
        assert_eq!(mapping.map("/CloudNAS/115").value, "/");
    }

    #[test]
    fn clouddrive_mounts_resolve_below_the_mount_root() {
        let mapping = Mapping::new(&server(""));
        let target = mapping
            .map("/CloudNAS/CloudDrive/光鸭云盘/媒体库/电影/片 (2026)/片 (2026) - 2160p.mkv");
        assert_eq!(target.kind, Kind::Path);
        assert_eq!(target.value, "/媒体库/电影/片 (2026)/片 (2026) - 2160p.mkv");

        let explicit = Mapping::new(&server("/CloudNAS/CloudDrive/光鸭云盘 => /光鸭"));
        assert_eq!(
            explicit
                .map("/CloudNAS/CloudDrive/光鸭云盘/媒体库/片.mkv")
                .value,
            "/光鸭/媒体库/片.mkv"
        );
    }

    #[test]
    fn our_own_direct_address_is_resolved_here() {
        let mapping = Mapping::new(&server("/CloudNAS/115 => /"));
        let mut index = Mutex::new(StrmIndex::new(&[]));
        let dir = std::env::temp_dir().join(format!("pley302-strm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Film.strm");
        std::fs::write(
            &file,
            "http://10.1.2.3:8096/d/CloudNAS/115/%E5%AA%92%E4%BD%93%E5%BA%93/x.mkv\n",
        )
        .unwrap();
        *index.get_mut().unwrap() = StrmIndex::new(&[dir.to_string_lossy().to_string()]);
        let target = resolve_media(&index, &mapping, "/Film.strm");
        assert_eq!(target.kind, Kind::Path);
        assert_eq!(target.value, "/媒体库/x.mkv");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_strm_holding_an_address_is_redirected_to_it() {
        let mapping = Mapping::new(&server(""));
        let dir = std::env::temp_dir().join(format!("pley302-strm-http-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Film.strm"),
            "#EXTM3U\nhttps://cdn.example.com/a.mkv|User-Agent=x\n",
        )
        .unwrap();
        let mut index = Mutex::new(StrmIndex::new(&[dir.to_string_lossy().to_string()]));
        index.get_mut().unwrap().refresh();
        let target = resolve_media(&index, &mapping, "/Film.strm");
        assert_eq!(target.kind, Kind::Http);
        assert_eq!(target.value, "https://cdn.example.com/a.mkv");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_guangya_play_address_uses_the_embedded_file_id() {
        let index = Mutex::new(StrmIndex::new(&[]));
        let mapping = Mapping::new(&server(""));
        let target = resolve_media(
            &index,
            &mapping,
            "http://127.0.0.1:12366/playgy/1978453338882474069/ADA9B2B9/17661107102/Movie.mkv",
        );
        assert_eq!(target.kind, Kind::Pickcode);
        assert_eq!(target.value, "1978453338882474069");

        let other = resolve_media(
            &index,
            &mapping,
            "http://127.0.0.1:12366/playgy/not-a-file/token/time/Movie.mkv",
        );
        assert_eq!(other.kind, Kind::Http);
    }

    #[test]
    fn strm_lookup_off_leaves_the_path_alone() {
        let mapping = Mapping::new(&server("/mnt/lib => /lib"));
        let dir = std::env::temp_dir().join(format!("pley302-strm-off-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Film.strm"), "https://cdn.example.com/a.mkv\n").unwrap();
        let mut index = Mutex::new(StrmIndex::new(&[dir.to_string_lossy().to_string()]));
        index.get_mut().unwrap().set_enabled(false);
        assert_eq!(index.get_mut().unwrap().refresh(), 0);
        let target = resolve_media(&index, &mapping, "/mnt/lib/Film.strm");
        assert_eq!(target.kind, Kind::Path);
        assert_eq!(target.value, "/lib/Film.strm");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
