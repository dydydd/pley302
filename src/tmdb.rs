use std::fmt;
use std::time::Duration;

use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const API: &str = "https://api.themoviedb.org/3";

/// Media categories supported by TMDB browsing, favorites and requests.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MediaKind {
    Movie,
    Tv,
}

impl MediaKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Tv => "tv",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "movie" => Some(Self::Movie),
            "tv" => Some(Self::Tv),
            _ => None,
        }
    }
}

impl TryFrom<String> for MediaKind {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or("unknown media kind")
    }
}

impl fmt::Display for MediaKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The TMDB fields returned by the portal's catalog.
#[derive(Serialize)]
pub(crate) struct Media {
    pub id: i64,
    pub kind: MediaKind,
    pub title: String,
    pub year: String,
    pub poster: String,
    pub overview: String,
}

impl Media {
    pub(crate) fn from_tmdb(item: &Value, kind: MediaKind) -> Option<Self> {
        if item["adult"].as_bool() == Some(true) {
            return None;
        }
        let id = item["id"].as_i64().filter(|id| *id > 0)?;
        let title = item["title"]
            .as_str()
            .or_else(|| item["name"].as_str())?
            .trim();
        if title.is_empty() {
            return None;
        }
        let date = item["release_date"]
            .as_str()
            .or_else(|| item["first_air_date"].as_str())
            .unwrap_or("");
        let poster = item["poster_path"]
            .as_str()
            .filter(|path| {
                path.strip_prefix('/').is_some_and(|path| {
                    !path.is_empty()
                        && path.len() <= 128
                        && path.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')
                        })
                })
            })
            .map(|path| format!("https://image.tmdb.org/t/p/w342{path}"))
            .unwrap_or_default();
        Some(Self {
            id,
            kind,
            title: title.chars().take(300).collect(),
            year: date
                .get(..4)
                .filter(|year| year.bytes().all(|byte| byte.is_ascii_digit()))
                .unwrap_or("")
                .into(),
            poster,
            overview: item["overview"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(600)
                .collect(),
        })
    }
}

/// A configured TMDB client using either a v3 key or a read token.
pub(crate) struct Tmdb<'a> {
    http: &'a Client,
    token: String,
    origin: &'a str,
}

pub(crate) enum TmdbError {
    NotConfigured,
    Unavailable,
    NotFound,
    InvalidCredential,
    RateLimited,
}

impl<'a> Tmdb<'a> {
    pub(crate) fn new(http: &'a Client, token: String) -> Self {
        Self {
            http,
            token,
            origin: API,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_origin(mut self, origin: &'a str) -> Self {
        self.origin = origin;
        self
    }

    pub(crate) fn is_configured(&self) -> bool {
        !self.token.trim().is_empty()
    }

    pub(crate) async fn get(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Value, TmdbError> {
        let token = self.token.trim();
        if token.is_empty() {
            return Err(TmdbError::NotConfigured);
        }
        let request = self
            .http
            .get(format!("{}{path}", self.origin))
            .query(params)
            .query(&[("language", "zh-CN")])
            .timeout(Duration::from_secs(10));
        let reply = Self::authenticate(request, token)
            .send()
            .await
            .map_err(|_| TmdbError::Unavailable)?;
        match reply.status().as_u16() {
            200..=299 => reply.json().await.map_err(|_| TmdbError::Unavailable),
            404 => Err(TmdbError::NotFound),
            401 | 403 => Err(TmdbError::InvalidCredential),
            429 => Err(TmdbError::RateLimited),
            _ => Err(TmdbError::Unavailable),
        }
    }

    fn authenticate(request: RequestBuilder, token: &str) -> RequestBuilder {
        if token.len() == 32 && token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            request.query(&[("api_key", token)])
        } else {
            request.bearer_auth(token)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::AUTHORIZATION;

    #[test]
    fn sends_v3_keys_as_query_parameters_and_read_tokens_as_bearer_auth() {
        let client = Client::new();
        let url = format!("{API}/movie/550");
        let key = "abcdef0123456789abcdef0123456789";
        let request = Tmdb::authenticate(client.get(&url), key).build().unwrap();
        assert_eq!(
            request.url().query(),
            Some(format!("api_key={key}").as_str())
        );
        assert!(!request.headers().contains_key(AUTHORIZATION));

        let request = Tmdb::authenticate(client.get(&url), "test.read.token")
            .build()
            .unwrap();
        assert!(request.url().query().is_none());
        assert_eq!(request.headers()[AUTHORIZATION], "Bearer test.read.token");
    }
}
