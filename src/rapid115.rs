//! Copy an owned 115 file into the playback account before minting its URL.

mod upload;

use std::time::Duration;

use driver115::{Client, cipher, driver};
use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE, USER_AGENT};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::Mutex;

use crate::library::{FileId, Library};
use crate::metrics;

pub(crate) struct Rapid115 {
    destination: Client,
    cid: String,
    scope: String,
    // Bounded, shared across proxy ports. A burst for one file can only copy it once.
    gates: [Mutex<()>; 64],
}

impl Rapid115 {
    pub(crate) fn new(cookie: &str, cid: &str, scope: String) -> Self {
        Self {
            destination: Client::new(cookie),
            cid: cid.trim().into(),
            scope,
            gates: std::array::from_fn(|_| Mutex::new(())),
        }
    }

    pub(crate) fn in_directory(&self, cid: &str) -> Result<Self, String> {
        if cid.is_empty() || !cid.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("115 播放目录 ID 无效".into());
        }
        let (accounts, _) = self.scope.rsplit_once(':').ok_or("115 播放账号无效")?;
        let cookie = driver::cookie(&self.destination)?;
        Ok(Self::new(&cookie, cid, format!("{accounts}:{cid}")))
    }

    pub(crate) async fn link(
        &self,
        source: &Client,
        library: &Library,
        file: &FileId,
        ua: &str,
    ) -> Result<String, String> {
        let code = &file.pickcode;
        if !is_pickcode(code) {
            return Err("主号文件的 pickcode 无效".into());
        }
        let mut previous_failure = None;
        let destination = library.rapid_copy(&self.scope, code)?;
        if let Some(destination) = destination {
            match self.mint(&destination, ua).await {
                Ok(url) => return Ok(url),
                Err(err) => previous_failure = Some((destination, err)),
            }
        }

        let index = usize::try_from(crc32fast::hash(code.as_bytes())).unwrap_or_default();
        let gate = self.gates[index % self.gates.len()].lock().await;
        let cached = library.rapid_copy(&self.scope, code)?;
        let pickcode = match (&previous_failure, cached) {
            (None, Some(cached)) => cached,
            (Some((failed, _)), Some(cached)) if failed != &cached => cached,
            _ => {
                let pickcode = self.find_or_copy(source, file, ua).await?;
                if let Some((failed, message)) = previous_failure
                    && failed == pickcode
                {
                    return Err(message);
                }
                library.store_rapid_copy(&self.scope, code, &pickcode)?;
                pickcode
            }
        };
        drop(gate);
        self.mint(&pickcode, ua).await
    }

    async fn find_or_copy(
        &self,
        source: &Client,
        file: &FileId,
        ua: &str,
    ) -> Result<String, String> {
        let source_link = if file.id.is_empty() {
            Some(
                download(source, &file.pickcode, ua)
                    .await
                    .map_err(|_| "无法获取主号文件的校验链接或文件 ID")?,
            )
        } else {
            None
        };
        let id = match &source_link {
            Some(link) => link.id.as_deref().ok_or("115 未返回主号文件 ID")?,
            None => &file.id,
        };
        let media = Media::load(source, id).await?;
        // A stable name lets us recover a transfer that succeeded before SQLite was updated.
        let name = media.destination_name(&file.pickcode);
        if let Some(code) = self.existing_copy(&name, &media).await? {
            return Ok(code);
        }

        let session = upload::Session::open(&self.destination, &self.cid).await?;
        let mut reply = session.init(&media, &name, None).await?;
        if status(&reply) == Some(7) {
            let sign_key = text(&reply, &["sign_key"]).ok_or("115 未返回秒传校验密钥")?;
            let range = text(&reply, &["sign_check"]).ok_or("115 未返回秒传校验范围")?;
            let range = ProofRange::parse(range, media.size)?;
            let link = match source_link {
                Some(link) => link,
                None => download(source, &file.pickcode, ua)
                    .await
                    .map_err(|_| "无法获取主号文件的校验链接")?,
            };
            let proof = range.hash(&source.http, &link.url, ua, media.size).await?;
            reply = session
                .init(&media, &name, Some((sign_key, &proof)))
                .await?;
        }
        match status(&reply) {
            Some(2) => {}
            Some(1) => return Err("115 未命中秒传".into()),
            Some(code) => {
                let status = match number(&reply, &["statuscode", "errno", "code"]) {
                    Some(error_code) if error_code != 0 => {
                        format!("status {code}，错误码 {error_code}")
                    }
                    _ => format!("status {code}"),
                };
                return Err(format!("115 小号秒传失败（{status}）"));
            }
            None => {
                let code = number(&reply, &["statuscode", "errno", "code"]);
                return Err(format!(
                    "115 拒绝小号秒传（错误码 {}）",
                    code.map_or("?".into(), |code| code.to_string())
                ));
            }
        }
        if let Some(code) =
            text(&reply, &["pickcode", "pick_code"]).filter(|code| is_pickcode(code))
        {
            return Ok(code.into());
        }
        self.existing_copy(&name, &media)
            .await?
            .ok_or_else(|| "115 秒传成功，但未找到小号文件的 pickcode".into())
    }

    async fn existing_copy(&self, name: &str, media: &Media) -> Result<Option<String>, String> {
        // Search by exact name and confirm the source hash and destination folder.
        let (_, found) = driver::search(&self.destination, name, &self.cid, 100, 0)
            .await
            .map_err(|_| "无法查询小号目标目录，请检查 Cookie 和目录 ID".to_string())?;
        for file in found {
            if file["name"].as_str() != Some(name)
                || file["is_dir"].as_bool() != Some(false)
                || !file["sha1"]
                    .as_str()
                    .is_some_and(|sha| sha.eq_ignore_ascii_case(&media.sha1))
            {
                continue;
            }
            let Some(code) = text(&file, &["pickcode"]).filter(|code| is_pickcode(code)) else {
                continue;
            };
            let parent = match id(&file, &["parent_id"]) {
                Some(parent) => parent,
                None => {
                    let fid = text(&file, &["id"]).ok_or("小号搜索结果缺少文件 ID")?;
                    let detail = driver::file_info(&self.destination, fid)
                        .await
                        .map_err(|_| "无法查看小号文件详情".to_string())?;
                    id(&detail["file"], &["parent_id", "category_id", "cid"]).unwrap_or_default()
                }
            };
            if parent == self.cid {
                return Ok(Some(code.into()));
            }
        }
        Ok(None)
    }

    async fn mint(&self, pickcode: &str, ua: &str) -> Result<String, String> {
        metrics::add(&metrics::MINTS);
        download(&self.destination, pickcode, ua)
            .await
            .map(|download| download.url)
            .map_err(|_| "无法获取小号播放直链，请检查小号登录状态和文件权限".into())
    }
}

struct Media {
    name: String,
    size: u64,
    sha1: String,
}

impl Media {
    async fn load(client: &Client, id: &str) -> Result<Self, String> {
        let details = driver::file_info(client, id)
            .await
            .map_err(|_| "无法查询主号文件详情".to_string())?;
        Self::from_info(&details["file"])
    }

    fn from_info(file: &Value) -> Result<Self, String> {
        let name = text(file, &["file_name", "name", "n"]).ok_or("主号文件缺少文件名")?;
        let size = number(file, &["file_size", "size", "s"]).ok_or("主号文件缺少大小")?;
        let sha1 = text(file, &["sha1", "file_sha1", "sha"])
            .filter(|s| s.len() == 40 && s.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or("主号文件缺少有效的 SHA-1")?;
        Ok(Self {
            name: name.into(),
            size,
            sha1: sha1.to_ascii_uppercase(),
        })
    }

    fn destination_name(&self, pickcode: &str) -> String {
        let name = format!("pley302-{:x}", Sha1::digest(pickcode));
        match self.name.rsplit_once('.') {
            Some((_, ext))
                if !ext.is_empty()
                    && ext.len() <= 16
                    && ext.bytes().all(|b| b.is_ascii_alphanumeric()) =>
            {
                format!("{name}.{ext}")
            }
            _ => name,
        }
    }
}

struct Download {
    id: Option<String>,
    url: String,
}

/// The app endpoint gives a URL usable with the matching UA and the file ID.
async fn download(client: &Client, pickcode: &str, ua: &str) -> Result<Download, String> {
    let cookie = driver::cookie(client)?;
    let sealed = cipher::rsa_encrypt(json!({"pickcode": pickcode}).to_string().as_bytes());
    let err = || "115 下载接口未返回文件和直链".to_string();
    let reply: Value = client
        .http
        .post("https://proapi.115.com/app/chrome/downurl")
        .header("Cookie", cookie)
        .header("Referer", "https://115.com/")
        .header(USER_AGENT, ua)
        .form(&[("data", sealed)])
        .send()
        .await
        .map_err(|_| err())?
        .error_for_status()
        .map_err(|_| err())?
        .json()
        .await
        .map_err(|_| err())?;
    let data = reply["data"].as_str().ok_or_else(err)?;
    let payload = cipher::rsa_decrypt(data).map_err(|_| err())?;
    let opened: Value = serde_json::from_slice(&payload).map_err(|_| err())?;
    let (file, file_id) = if opened.get("url").is_some() {
        (&opened, id(&opened, &["file_id", "fid"]))
    } else {
        let entries = opened.as_object().ok_or_else(err)?;
        let (file_id, file) = entries
            .iter()
            .next()
            .filter(|_| entries.len() == 1)
            .ok_or_else(err)?;
        (file, file_id.parse::<u64>().ok().map(|id| id.to_string()))
    };
    let url = file["url"]["url"]
        .as_str()
        .or_else(|| file["url"].as_str())
        .ok_or_else(err)?;
    if !url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https")) {
        return Err(err());
    }
    Ok(Download {
        id: file_id,
        url: url.into(),
    })
}

struct ProofRange {
    start: u64,
    end: u64,
}

impl ProofRange {
    fn parse(value: &str, size: u64) -> Result<Self, String> {
        let value = value.strip_prefix("bytes=").unwrap_or(value);
        let parsed = value.split_once('-').and_then(|(start, end)| {
            Some(Self {
                start: start.parse().ok()?,
                end: end.parse().ok()?,
            })
        });
        parsed
            .filter(|range| {
                range.start <= range.end
                    && range.end < size
                    && range.end - range.start < 8 * 1024 * 1024
            })
            .ok_or_else(|| "115 返回了无效的秒传校验范围".into())
    }

    async fn hash(
        &self,
        client: &reqwest::Client,
        url: &str,
        ua: &str,
        size: u64,
    ) -> Result<String, String> {
        let Self { start, end } = *self;
        let error = "主号直链未返回完整的校验片段";
        let mut response = client
            .get(url)
            .header(RANGE, format!("bytes={start}-{end}"))
            .header(USER_AGENT, ua)
            .header(ACCEPT_ENCODING, "identity")
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|_| "无法从主号读取秒传校验片段")?;
        let expected = format!("bytes {start}-{end}/{size}");
        if response.status() != reqwest::StatusCode::PARTIAL_CONTENT
            || response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                != Some(expected.as_str())
        {
            return Err(error.into());
        }
        let length = end - start + 1;
        let mut received = 0;
        let mut hasher = Sha1::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| error)? {
            received += chunk.len() as u64;
            if received > length {
                return Err(error.into());
            }
            hasher.update(chunk);
        }
        if received != length {
            return Err(error.into());
        }
        Ok(format!("{:X}", hasher.finalize()))
    }
}

fn is_pickcode(code: &str) -> bool {
    !code.is_empty() && code.len() <= 64 && code.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn text<'a>(value: &'a Value, fields: &[&str]) -> Option<&'a str> {
    fields
        .iter()
        .find_map(|field| value[*field].as_str().filter(|text| !text.is_empty()))
}

fn number(value: &Value, fields: &[&str]) -> Option<u64> {
    fields.iter().find_map(|field| {
        let value = &value[*field];
        value.as_u64().or_else(|| value.as_str()?.parse().ok())
    })
}

fn id(value: &Value, fields: &[&str]) -> Option<String> {
    number(value, fields).map(|id| id.to_string())
}

fn status(reply: &Value) -> Option<u64> {
    number(reply, &["status"])
}

#[cfg(test)]
mod tests {
    use axum::{Router, http::HeaderMap, routing::get};

    use super::*;

    #[tokio::test]
    async fn range_proof_reads_and_hashes_only_the_requested_bytes() {
        let app = Router::new()
            .route(
                "/honors-range",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers[RANGE], "bytes=2-4");
                    assert_eq!(headers[USER_AGENT], "TestPlayer");
                    assert!(!headers.contains_key("cookie"));
                    (
                        reqwest::StatusCode::PARTIAL_CONTENT,
                        [(CONTENT_RANGE, "bytes 2-4/10")],
                        "abc",
                    )
                }),
            )
            .route("/ignores-range", get(|| async { "abcdefghij" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        let range = ProofRange::parse("2-4", 10).unwrap();
        let result = range
            .hash(&client, &format!("{origin}/honors-range"), "TestPlayer", 10)
            .await
            .unwrap();
        assert_eq!(result, "A9993E364706816ABA3E25717850C26C9CD0D89D");
        assert!(
            range
                .hash(
                    &client,
                    &format!("{origin}/ignores-range"),
                    "TestPlayer",
                    10
                )
                .await
                .is_err()
        );
        assert!(ProofRange::parse("4-20", 10).is_err());
    }

    #[test]
    fn file_info_can_contain_string_sizes_and_lowercase_hashes() {
        let file = json!({
            "file_name": "movie.mkv",
            "size": "12345678901",
            "sha1": "a9993e364706816aba3e25717850c26c9cd0d89d",
        });
        let media = Media::from_info(&file).unwrap();
        assert_eq!(media.size, 12_345_678_901);
        assert_eq!(media.sha1, "A9993E364706816ABA3E25717850C26C9CD0D89D");
        assert_eq!(
            media.destination_name("abc"),
            "pley302-a9993e364706816aba3e25717850c26c9cd0d89d.mkv"
        );
    }
}
