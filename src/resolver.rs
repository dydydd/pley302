//! What the proxy needs from a cloud drive, so a test can stand in for it.

use async_trait::async_trait;

use crate::library::Stats;
use crate::mapping::Target;

/// The signed-in media user a playback link is minted for.
///
/// `name` is the normalised account name. Personal drive bindings follow that
/// name, so replacing the media server keeps the same user on the same account.
#[derive(Clone, Copy)]
pub struct Viewer<'a> {
    pub id: &'a str,
    pub name: Option<&'a str>,
    /// A stable per-device playback key (usually a hash of the access token),
    /// used to keep one copy per device while still separating concurrent
    /// viewers that watch the same file.
    pub session: &'a str,
}

/// Issues playback links for an authenticated user's drive binding.
///
/// The proxy holds a trait object so tests can supply a resolver without driving 115.
#[async_trait]
pub trait Resolver: Send + Sync {
    /// The authenticated user's playback URL, or None if they have no binding.
    async fn resolve_for_user(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
        viewer: Viewer<'_>,
    ) -> Result<Option<String>, String>;

    /// Drop the current cache entries for this signed URL.
    fn clear_url(&self, _url: &str) {}

    /// Drop the links minted so far; the source index stays.
    fn clear(&self);

    /// Forget what the source account holds.
    fn clear_index(&self);

    fn stats(&self) -> Stats;

    /// Refresh any long-lived tokens the drive owns. Called periodically by the
    /// runtime so playback does not wait for an expired token to be noticed.
    async fn refresh_tokens(&self) -> Result<(), String> {
        Ok(())
    }
}
