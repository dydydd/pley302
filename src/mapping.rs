//! Path mapping and the `.strm` table.
//!
//! Emby reports the path it sees in its library (a mount of the cloud drive).
//! 115 only answers for its own view of the same file, so the user writes
//! `a => b` rules, applied longest prefix first.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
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
            .filter(|path| {
                let path = Path::new(path);
                path.is_absolute() && path.parent().is_some()
            })
            .map(|path| normalise(&path))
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

    /// Open a regular file under a configured local media root.
    pub(crate) async fn open_local(&self, path: &str) -> Option<tokio::fs::File> {
        let root = self
            .local
            .iter()
            .filter(|root| Self::under(path, root))
            .max_by_key(|root| root.len())?;
        let candidate = Path::new(path);
        if candidate
            .components()
            .any(|part| part == Component::ParentDir)
        {
            return None;
        }
        let root = tokio::fs::canonicalize(root).await.ok()?;
        let resolved = tokio::fs::canonicalize(candidate).await.ok()?;
        if root.parent().is_none()
            || !resolved.starts_with(&root)
            || !tokio::fs::metadata(&resolved).await.ok()?.is_file()
        {
            return None;
        }
        tokio::fs::File::open(resolved).await.ok()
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

/// Index local and upstream library paths, with a fallback for unique filenames.
#[derive(Debug)]
pub struct StrmIndex {
    roots: Vec<String>,
    ttl: Duration,
    built_at: Instant,
    map: HashMap<String, Vec<StrmFile>>,
    filled: bool,
    /// When disabled the directory tree and its files are never opened.
    enabled: bool,
}

#[derive(Debug, Clone)]
struct StrmFile {
    path: PathBuf,
    root: PathBuf,
    relative: PathBuf,
}

impl StrmIndex {
    pub fn new(roots: &[String]) -> Self {
        Self {
            roots: roots.to_vec(),
            ttl: Duration::from_secs(120),
            built_at: Instant::now(),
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
            return 0;
        }

        let mut map: HashMap<String, Vec<StrmFile>> = HashMap::new();
        let mut visited = HashSet::new();
        let mut count = 0;
        for root in &self.roots {
            let Ok(canonical) = Path::new(root).canonicalize() else {
                continue;
            };
            if canonical.parent().is_none() || !canonical.is_dir() {
                continue;
            }
            let mut stack = vec![PathBuf::from(root)];
            while let Some(directory) = stack.pop() {
                if !visited.insert(directory.clone()) {
                    continue;
                }
                let Ok(entries) = std::fs::read_dir(directory) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let Ok(kind) = entry.file_type() else {
                        continue;
                    };
                    let path = entry.path();
                    if kind.is_dir() {
                        stack.push(path);
                    } else if kind.is_file() {
                        let Some(extension) = path.extension().and_then(|value| value.to_str())
                        else {
                            continue;
                        };
                        if !extension.eq_ignore_ascii_case("strm") {
                            continue;
                        }
                        let (Some(name), Some(stem)) = (
                            path.file_name().and_then(|name| name.to_str()),
                            path.file_stem().and_then(|stem| stem.to_str()),
                        ) else {
                            continue;
                        };
                        let Ok(relative) = path.strip_prefix(root) else {
                            continue;
                        };
                        let file = StrmFile {
                            path: path.clone(),
                            root: canonical.clone(),
                            relative: relative.to_owned(),
                        };
                        map.entry(name.into()).or_default().push(file.clone());
                        map.entry(stem.into()).or_default().push(file);
                        count += 1;
                    }
                }
            }
        }
        self.map = map;
        self.built_at = Instant::now();
        self.filled = true;
        count
    }

    fn locate_file(&mut self, name: &str) -> Option<&StrmFile> {
        if !self.enabled {
            return None;
        }
        if !self.filled || self.built_at.elapsed() > self.ttl {
            self.refresh();
        }
        // Full paths are preferred, including upstream mounts that share the directory suffix.
        let name = name.replace('\\', "/");
        let requested = Path::new(&name);
        let base = requested.file_name()?.to_str()?;
        let candidates = self.map.get(base)?;
        if let Some(exact) = candidates.iter().find(|file| file.path == requested) {
            return Some(exact);
        }
        if let [only] = candidates.as_slice() {
            return Some(only);
        }

        // Compare the subdirectory under each configured root when absolute mount paths differ.
        let mut matching = candidates.iter().filter(|file| {
            file.relative.components().count() > 1 && requested.ends_with(&file.relative)
        });
        let first = matching.next()?;
        matching.next().is_none().then_some(first)
    }

    pub fn locate(&mut self, name: &str) -> Option<PathBuf> {
        self.locate_file(name).map(|file| file.path.clone())
    }

    /// Read the first meaningful line of the `.strm` file `name` points at.
    pub fn target(&mut self, name: &str) -> Option<String> {
        const MAX_STRM_BYTES: u64 = 64 * 1024;
        let file = self.locate_file(name)?;
        let path = file.path.canonicalize().ok()?;
        if !path.starts_with(&file.root) || !path.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_STRM_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_STRM_BYTES {
            return None;
        }
        String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
    }
}

/// Resolve a source that the gateway is configured to deliver.
pub(crate) fn resolve_configured_media(
    index: &Mutex<StrmIndex>,
    mapping: &Mapping,
    source: &str,
) -> Option<Target> {
    if mapping.is_ignored(source) {
        return None;
    }
    let source_url = web_url(source);
    let source_path = source.replace('\\', "/");
    let extension = Path::new(&source_path)
        .extension()
        .and_then(|value| value.to_str());
    let is_strm = extension.is_some_and(|extension| extension.eq_ignore_ascii_case("strm"));
    let name_only = !source_path.trim_matches('/').contains('/');
    let from_strm = if source_url.is_none() && (is_strm || name_only) {
        let mut index = index.lock().ok()?;
        let target = index.target(source);
        if is_strm && index.enabled() && target.is_none() {
            return None;
        }
        target
    } else {
        None
    };
    let media = from_strm.as_deref().unwrap_or(source);
    if mapping.is_ignored(media) {
        return None;
    }
    let map = |path: &str| {
        if mapping.is_ignored(path) {
            None
        } else if from_strm.is_some() {
            // A local, explicitly indexed stream file can point directly into the drive.
            Some(mapping.map(path))
        } else {
            mapping.configured_target(path)
        }
    };
    if let Some(address) = web_url(media) {
        if let Some(file_id) = guangya_play_file(address) {
            return Some(Target {
                kind: Kind::Pickcode,
                value: file_id,
                source: source.to_owned(),
            });
        }
        if let Some(path) = self_reference(address) {
            return map(&path);
        }
        return Some(Target {
            kind: Kind::Http,
            value: address.into(),
            source: source.to_owned(),
        });
    }
    map(media)
}

fn web_url(text: &str) -> Option<&str> {
    let address = text.split('|').next()?.trim();
    let url = url::Url::parse(address).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(address)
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
        let target = resolve_configured_media(&index, &mapping, "/Film.strm").unwrap();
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
        let target = resolve_configured_media(&index, &mapping, "/Film.strm").unwrap();
        assert_eq!(target.kind, Kind::Http);
        assert_eq!(target.value, "https://cdn.example.com/a.mkv");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_guangya_play_address_uses_the_embedded_file_id() {
        let index = Mutex::new(StrmIndex::new(&[]));
        let mapping = Mapping::new(&server(""));
        let target = resolve_configured_media(
            &index,
            &mapping,
            "http://127.0.0.1:12366/playgy/1978453338882474069/example/17661107102/Movie.mkv",
        )
        .unwrap();
        assert_eq!(target.kind, Kind::Pickcode);
        assert_eq!(target.value, "1978453338882474069");

        let other = resolve_configured_media(
            &index,
            &mapping,
            "http://127.0.0.1:12366/playgy/not-a-file/token/time/Movie.mkv",
        )
        .unwrap();
        assert_eq!(other.kind, Kind::Http);
    }

    #[test]
    fn strm_uses_the_requested_directory_and_rejects_ambiguous_names() {
        let dir = std::env::temp_dir().join(format!("yingdu-strm-name-{}", std::process::id()));
        let drama = dir.join("Drama");
        let comedy = dir.join("Comedy");
        std::fs::create_dir_all(&drama).unwrap();
        std::fs::create_dir_all(&comedy).unwrap();
        std::fs::write(drama.join("Film.strm"), "https://cdn.example/drama").unwrap();
        std::fs::write(comedy.join("Film.strm"), "https://cdn.example/comedy").unwrap();
        let mut index = StrmIndex::new(&[dir.to_string_lossy().into_owned()]);
        assert_eq!(index.refresh(), 2);
        assert_eq!(
            index
                .target(drama.join("Film.strm").to_str().unwrap())
                .as_deref(),
            Some("https://cdn.example/drama")
        );
        assert_eq!(
            index.target("/upstream/Comedy/Film.strm").as_deref(),
            Some("https://cdn.example/comedy")
        );
        assert!(index.target("Film.strm").is_none());
        assert!(index.target("Film").is_none());
        std::fs::remove_dir_all(dir).unwrap();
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
        let target = resolve_configured_media(&index, &mapping, "/mnt/lib/Film.strm").unwrap();
        assert_eq!(target.kind, Kind::Path);
        assert_eq!(target.value, "/lib/Film.strm");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
