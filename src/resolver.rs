//! What the proxy needs from 115, so a test can stand in for it.

use async_trait::async_trait;

use crate::library::Stats;
use crate::mapping::Target;

/// Issues 115 playback links for an authenticated user's binding.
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
        user_id: &str,
    ) -> Result<Option<String>, String>;

    /// Drop the links minted so far; the source index stays.
    fn clear(&self);

    /// Forget what the source account holds.
    fn clear_index(&self);

    fn stats(&self) -> Stats;
}

#[async_trait]
impl Resolver for crate::guangya::Guangya {
    async fn resolve_for_user(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
        _user_id: &str,
    ) -> Result<Option<String>, String> {
        crate::guangya::Guangya::resolve(self, target, user_agent, fresh)
            .await
            .map(Some)
    }

    fn clear(&self) {
        crate::guangya::Guangya::clear(self)
    }

    fn clear_index(&self) {
        crate::guangya::Guangya::clear_index(self)
    }

    fn stats(&self) -> crate::library::Stats {
        crate::guangya::Guangya::library(self).stats()
    }
}
