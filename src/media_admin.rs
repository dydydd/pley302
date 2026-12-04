use std::time::Duration;

use reqwest::{Method, Response, StatusCode, header::HeaderValue};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::account_store::{LibraryAccess, PlaybackPermissions};
use crate::config::{MediaServer, MediaServerKind, normalize_user_id};
use crate::playback::ActivePlayback;
use crate::portal::MEDIA_HTTP;
use crate::upstream;

/// Administrative requests stay on the configured upstream and never follow redirects.
pub(crate) struct MediaAdmin<'a> {
    server: &'a MediaServer,
    token: &'a str,
}

#[derive(Debug)]
pub(crate) enum AdminError {
    Credentials,
    InvalidKey,
    Unsupported,
    Conflict,
    NotFound,
    Rejected,
    Unavailable,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct MediaUser {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub policy: Value,
    pub last_activity_date: Option<String>,
    #[serde(default)]
    pub has_password: bool,
}

impl MediaUser {
    pub(crate) fn is_admin(&self) -> bool {
        self.policy["IsAdministrator"] == true
    }

    pub(crate) fn is_disabled(&self) -> bool {
        self.policy["IsDisabled"] == true
    }

    pub(crate) fn access(&self) -> LibraryAccess {
        LibraryAccess {
            all_libraries: self.policy["EnableAllFolders"] == true,
            library_ids: self.policy["EnabledFolders"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        }
    }

    pub(crate) fn editable(&self) -> bool {
        self.policy["IsAdministrator"] == false && self.policy["EnableAllFolders"].is_boolean()
    }

    pub(crate) fn permissions(&self) -> PlaybackPermissions {
        PlaybackPermissions {
            remote_access: self.policy["EnableRemoteAccess"].as_bool(),
            playback: self.policy["EnableMediaPlayback"].as_bool(),
            downloads: self.policy["EnableContentDownloading"].as_bool(),
            video_transcoding: self.policy["EnableVideoPlaybackTranscoding"].as_bool(),
            audio_transcoding: self.policy["EnableAudioPlaybackTranscoding"].as_bool(),
            remuxing: self.policy["EnablePlaybackRemuxing"].as_bool(),
            hidden: self.policy["IsHidden"].as_bool(),
            concurrent_streams: self.policy["SimultaneousStreamLimit"]
                .as_u64()
                .and_then(|value| u16::try_from(value).ok()),
            remote_bitrate_kbps: self.policy["RemoteClientBitrateLimit"]
                .as_u64()
                .and_then(|value| u32::try_from(value / 1000).ok()),
        }
    }

    pub(crate) fn policy_for(
        &self,
        access: Option<&LibraryAccess>,
        permissions: &PlaybackPermissions,
    ) -> Value {
        let mut policy = self.policy.clone();
        if let Some(access) = access {
            policy["EnableAllFolders"] = json!(access.all_libraries);
            policy["EnabledFolders"] = json!(access.library_ids);
        }
        for (field, enabled) in [
            ("EnableRemoteAccess", permissions.remote_access),
            ("EnableMediaPlayback", permissions.playback),
            ("EnableContentDownloading", permissions.downloads),
            (
                "EnableVideoPlaybackTranscoding",
                permissions.video_transcoding,
            ),
            (
                "EnableAudioPlaybackTranscoding",
                permissions.audio_transcoding,
            ),
            ("EnablePlaybackRemuxing", permissions.remuxing),
            ("IsHidden", permissions.hidden),
        ] {
            if let Some(enabled) = enabled {
                policy[field] = json!(enabled);
            }
        }
        if let Some(limit) = permissions.concurrent_streams {
            policy["SimultaneousStreamLimit"] = json!(limit);
        }
        if let Some(limit) = permissions.remote_bitrate_kbps {
            policy["RemoteClientBitrateLimit"] = json!(limit * 1000);
        }
        policy
    }
}

/// A selectable library. Emby permissions use its GUID, rather than the item ID.
#[derive(Serialize)]
pub(crate) struct MediaLibrary {
    pub id: String,
    pub name: String,
}

impl MediaAdmin<'_> {
    pub(crate) fn new<'a>(server: &'a MediaServer, token: &'a str) -> MediaAdmin<'a> {
        MediaAdmin { server, token }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Response, AdminError> {
        let mut request = upstream::with_token(
            MEDIA_HTTP.request(method, self.server.upstream_url(path)),
            self.server.kind(),
            self.token,
        )
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(10));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let reply = request.send().await.map_err(|_| AdminError::Unavailable)?;
        match reply.status() {
            status if status.is_success() => Ok(reply),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(AdminError::Credentials),
            StatusCode::NOT_FOUND => Err(AdminError::NotFound),
            StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => {
                Err(AdminError::Unsupported)
            }
            StatusCode::CONFLICT => Err(AdminError::Conflict),
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Err(AdminError::Rejected),
            _ => Err(AdminError::Unavailable),
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, AdminError> {
        self.send(Method::GET, path, None)
            .await?
            .json()
            .await
            .map_err(|_| AdminError::Unsupported)
    }

    pub(crate) async fn validate_key(&self) -> Result<(), AdminError> {
        if self.token.len() > 1024 || HeaderValue::from_str(self.token).is_err() {
            return Err(AdminError::InvalidKey);
        }
        if self.server.kind() == MediaServerKind::Jellyfin {
            self.libraries().await?;
        }
        self.users().await.map(|_| ())
    }

    pub(crate) async fn users(&self) -> Result<Vec<MediaUser>, AdminError> {
        self.get("/Users").await
    }

    pub(crate) async fn user(&self, id: &str) -> Result<MediaUser, AdminError> {
        self.get(&format!("/Users/{id}")).await
    }

    pub(crate) async fn libraries(&self) -> Result<Vec<MediaLibrary>, AdminError> {
        let (feed, id_field): (Vec<Value>, &str) =
            if self.server.kind() == MediaServerKind::Jellyfin {
                (self.get("/Library/VirtualFolders").await?, "ItemId")
            } else {
                match self.get("/Library/SelectableMediaFolders").await {
                    Ok(items) => (items, "Guid"),
                    Err(AdminError::NotFound | AdminError::Unsupported) => {
                        (self.get("/Library/VirtualFolders").await?, "ItemId")
                    }
                    Err(err) => return Err(err),
                }
            };
        Ok(feed
            .into_iter()
            .filter_map(|folder| {
                if folder["IsUserAccessConfigurable"] == false {
                    return None;
                }
                let id = folder[id_field]
                    .as_str()
                    .or_else(|| folder["Id"].as_str())?;
                normalize_user_id(id)?;
                Some(MediaLibrary {
                    id: id.into(),
                    name: folder["Name"].as_str()?.into(),
                })
            })
            .collect())
    }

    pub(crate) async fn create(&self, name: &str, password: &str) -> Result<MediaUser, AdminError> {
        self.send(
            Method::POST,
            "/Users/New",
            Some(json!({"Name":name, "Password":password})),
        )
        .await?
        .json()
        .await
        .map_err(|_| AdminError::Unsupported)
    }

    pub(crate) async fn set_policy(&self, id: &str, policy: Value) -> Result<(), AdminError> {
        self.send(Method::POST, &format!("/Users/{id}/Policy"), Some(policy))
            .await
            .map(|_| ())
    }

    pub(crate) async fn ensure_password(
        &self,
        user: &MediaUser,
        password: &str,
    ) -> Result<(), AdminError> {
        if user.has_password {
            return Ok(());
        }
        let path = if self.server.kind() == MediaServerKind::Jellyfin {
            format!("/Users/Password?userId={}", user.id)
        } else {
            format!("/Users/{}/Password", user.id)
        };
        self.send(
            Method::POST,
            &path,
            Some(json!({"Id":user.id,"NewPw":password,"ResetPassword":false})),
        )
        .await
        .map(|_| ())
    }

    pub(crate) async fn rollback_create(&self, id: &str) -> bool {
        matches!(
            self.send(Method::DELETE, &format!("/Users/{id}"), None)
                .await,
            Ok(_) | Err(AdminError::NotFound)
        )
    }

    pub(crate) async fn active_playbacks(&self) -> Result<Vec<ActivePlayback>, AdminError> {
        let sessions: Vec<Value> = self.get("/Sessions").await?;
        Ok(sessions
            .into_iter()
            .filter_map(ActivePlayback::from_session)
            .collect())
    }

    pub(crate) async fn playback_poster(&self, id: &str) -> Result<Response, AdminError> {
        self.send(
            Method::GET,
            &format!("/Items/{id}/Images/Primary?maxWidth=220&quality=82"),
            None,
        )
        .await
    }
}
