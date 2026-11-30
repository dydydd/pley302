//! What the proxy needs from 115, so a test can stand in for it.

use async_trait::async_trait;

use crate::mapping::Target;

#[async_trait]
pub trait Resolver: Send + Sync {
    /// A URL for the target, minted or reused; `fresh` skips the cache.
    async fn resolve(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
    ) -> Result<String, String>;

    /// Drop everything held: file ids, directory ids, minted links.
    fn clear(&self);
}

#[async_trait]
impl Resolver for crate::v115::V115 {
    async fn resolve(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
    ) -> Result<String, String> {
        crate::v115::V115::resolve(self, target, user_agent, fresh).await
    }

    fn clear(&self) {
        crate::v115::V115::clear(self)
    }
}
