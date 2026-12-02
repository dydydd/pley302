//! The upload-init exchange, adapted from driver115's MIT-licensed upload
//! module (dydydd). The pinned driver does not accept a range proof yet.

use std::time::{SystemTime, UNIX_EPOCH};

use aes::cipher::{
    BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::NoPadding, block_padding::Pkcs7,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use driver115::{Client, driver};
use serde_json::Value;
use sha1::{Digest, Sha1};

use super::Media;

const KEY: [u8; 16] = [
    0xfb, 0x1a, 0x19, 0xd6, 0x52, 0xf5, 0xaa, 0xf7, 0xbc, 0x65, 0x1d, 0x0f, 0x69, 0xbf, 0x42, 0x2f,
];
const IV: [u8; 16] = [
    0x69, 0xbf, 0x42, 0x2f, 0x49, 0x96, 0x05, 0x50, 0xa0, 0xad, 0x44, 0xec, 0x34, 0x46, 0xcb, 0x4c,
];
const PUBLIC_KEY: [u8; 30] = [
    0x1d, 0x03, 0x0e, 0x80, 0xa1, 0x78, 0xdc, 0xee, 0xce, 0xcd, 0xa3, 0x77, 0xde, 0x12, 0x8d, 0x8e,
    0xd9, 0xdd, 0xcf, 0x55, 0xae, 0x61, 0xed, 0x46, 0xea, 0x12, 0x1a, 0x1c, 0xfc, 0x81,
];
const APP_VERSION: &str = "36.2.28";

pub(super) struct Session<'a> {
    client: &'a Client,
    cookie: String,
    user_id: String,
    user_key: String,
    target: String,
}

impl<'a> Session<'a> {
    pub(super) async fn open(client: &'a Client, cid: &str) -> Result<Self, String> {
        let cookie = driver::cookie(client)?;
        let (user_id, user_key) = driver::upload_key(client)
            .await
            .map_err(|_| "无法从 115 获取个人账号上传密钥".to_string())?;
        Ok(Self {
            client,
            cookie,
            user_id,
            user_key,
            target: format!("U_1_{cid}"),
        })
    }

    pub(super) async fn init(
        &self,
        media: &Media,
        name: &str,
        proof: Option<(&str, &str)>,
    ) -> Result<Value, String> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "无法获取秒传时间戳")?
            .as_secs();
        let timestamp = u32::try_from(timestamp).map_err(|_| "秒传时间戳超出范围")?;
        let mut body = self.signed_form(media, name, proof, timestamp).into_bytes();
        let len = body.len();
        body.resize(len + 16, 0);
        let encrypted = cbc::Encryptor::<aes::Aes128>::new(&KEY.into(), &IV.into())
            .encrypt_padded_mut::<Pkcs7>(&mut body, len)
            .map_err(|_| "无法编码秒传请求")?
            .len();
        body.truncate(encrypted);

        let response = self
            .client
            .http
            .post("https://uplb.115.com/4.0/initupload.php")
            .query(&[("k_ec", exchange_token(timestamp))])
            .header("Cookie", &self.cookie)
            .header("User-Agent", format!("Mozilla/5.0 115disk/{APP_VERSION} 115Browser/{APP_VERSION} 115wangpan_android/{APP_VERSION}"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|_| "115 秒传请求失败")?;
        if !response.status().is_success() {
            return Err(format!("115 秒传返回 HTTP {}", response.status()));
        }
        let raw = response
            .bytes()
            .await
            .map_err(|_| "无法读取 115 秒传响应")?;
        decode_reply(&raw).ok_or_else(|| "无法解码 115 秒传响应".to_string())
    }

    fn signed_form(
        &self,
        media: &Media,
        name: &str,
        proof: Option<(&str, &str)>,
        timestamp: u32,
    ) -> String {
        let (sign_key, sign_val) = proof.unwrap_or_default();
        let inner = Sha1::digest(format!("{}{}{}0", self.user_id, media.sha1, self.target));
        let sig = Sha1::digest(format!("{}{inner:x}000000", self.user_key));
        let user_hash = md5::compute(self.user_id.as_bytes());
        let token = md5::compute(format!(
            "Qclm8MGWUv59TnrR0XPg{}{}{sign_key}{sign_val}{}{timestamp}{user_hash:x}{APP_VERSION}",
            media.sha1, media.size, self.user_id,
        ));
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.append_pair("appversion", APP_VERSION)
            .append_pair("fileid", &media.sha1)
            .append_pair("filename", name)
            .append_pair("filesize", &media.size.to_string())
            .append_pair("sig", &format!("{sig:X}"));
        if let Some((key, value)) = proof {
            form.append_pair("sign_key", key)
                .append_pair("sign_val", value);
        }
        form.append_pair("t", &timestamp.to_string())
            .append_pair("target", &self.target)
            .append_pair("token", &format!("{token:x}"))
            .append_pair("topupload", "true")
            .append_pair("userid", &self.user_id)
            .append_pair("userkey", &self.user_key);
        form.finish()
    }
}

fn exchange_token(timestamp: u32) -> String {
    let salt = b"^j>WD3Kr?J2gLFjD4W2y@";
    let mut body = Vec::from(salt.as_slice());
    body.extend_from_slice(&PUBLIC_KEY[..15]);
    body.extend_from_slice(b"\0s\0\0\0");
    body.extend_from_slice(&timestamp.to_le_bytes());
    body.extend_from_slice(&PUBLIC_KEY[15..]);
    body.extend_from_slice(b"\0\x01\0\0\0");
    body.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
    STANDARD.encode(&body[salt.len()..])
}

fn decode_reply(raw: &[u8]) -> Option<Value> {
    if let Ok(json) = serde_json::from_slice(raw) {
        return Some(json);
    }
    for payload in [Some(raw), raw.get(4..)].into_iter().flatten() {
        // Some responses have four framing bytes and/or an unencrypted tail.
        let mut data = payload[..(payload.len() & !15)].to_vec();
        let Ok(plain) = cbc::Decryptor::<aes::Aes128>::new(&KEY.into(), &IV.into())
            .decrypt_padded_mut::<NoPadding>(&mut data)
        else {
            continue;
        };
        if let Some(json) = decode_payload(plain) {
            return Some(json);
        }
    }
    None
}

fn decode_payload(plain: &[u8]) -> Option<Value> {
    let unpadded = plain.last().copied().map(usize::from).and_then(|count| {
        let tail = plain.get(plain.len().checked_sub(count)?..)?;
        (count > 0 && count <= 16 && tail.iter().all(|&byte| usize::from(byte) == count))
            .then(|| &plain[..plain.len() - count])
    });
    let plain = unpadded.unwrap_or(plain);
    if let Ok(json) = serde_json::from_slice(plain) {
        return Some(json);
    }
    let mut chunks = plain;
    let mut decoded = Vec::new();
    while let Some(length) = chunks.first_chunk::<2>() {
        let size = usize::from(u16::from_le_bytes(*length));
        if size == 0 {
            break;
        }
        let block = chunks.get(2..2 + size)?;
        decoded.extend(lz4_flex::block::decompress(block, 0x2000).ok()?);
        chunks = &chunks[2 + size..];
    }
    serde_json::from_slice(&decoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn signs_the_file_id_and_includes_proof_only_when_requested() {
        let client = Client::new("");
        let session = Session {
            client: &client,
            cookie: String::new(),
            user_id: "123456".into(),
            user_key: "test-upload-key".into(),
            target: "U_1_42".into(),
        };
        let name = "play sample.mkv";
        let media = Media::from_info(&json!({
            "name": name, "size": 987654, "sha1": "abcdef0123456789abcdef0123456789abcdef01",
        }))
        .unwrap();
        let first = session.signed_form(&media, name, None, 1_700_000_000);
        assert!(!first.contains("appid="));
        assert!(!first.contains("sign_key="));
        assert!(!first.contains("sign_val="));
        let proof = session.signed_form(&media, name, Some(("challenge", "AA11")), 1_700_000_000);
        assert_eq!(
            proof,
            concat!(
                "appversion=36.2.28&fileid=ABCDEF0123456789ABCDEF0123456789ABCDEF01",
                "&filename=play+sample.mkv&filesize=987654&sig=2819B0FFFB139A9FD58F341D3FACC98200CC1147",
                "&sign_key=challenge&sign_val=AA11&t=1700000000&target=U_1_42",
                "&token=9c724c4530f894c03c06c555768d73de&topupload=true&userid=123456&userkey=test-upload-key"
            )
        );
    }

    #[test]
    fn upload_exchange_matches_the_wire_format() {
        assert_eq!(
            exchange_token(1_700_000_000),
            "HQMOgKF43O7OzaN33hKNAHMAAAAA8VNljtndz1WuYe1G6hIaHPyBAAEAAACWHoRq"
        );
        // AES-CBC fixture with an LZ4-framed challenge payload.
        let raw = STANDARD
            .decode("gwBy4fDrnWhF/kEYTOxpwK5cG/jxOwgbZW0XqVdyG4WS479LOFp2AANQwy54saY6nrMsdhfjIDy2k2CMFANO0Q==")
            .unwrap();
        let expected = json!({"status": 7, "sign_key": "abc", "sign_check": "2-4"});
        assert_eq!(decode_reply(&raw), Some(expected.clone()));
        let mut framed = vec![0, 1, 2, 3];
        framed.extend_from_slice(&raw);
        assert_eq!(decode_reply(&framed), Some(expected));
    }
}
