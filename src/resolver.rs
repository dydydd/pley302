//! What the proxy needs from 115, so a test can stand in for it.

use async_trait::async_trait;

use crate::mapping::Target;

#[async_trait]
pub trait Resolver: Send + Sync {
    /// The User-Agent the provider will bind a minted media URL to.
    fn effective_user_agent(&self, requested: &str) -> String;

    /// A URL for the target, minted or reused; `fresh` skips the cache.
    async fn resolve(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
    ) -> Result<String, String>;

    /// Drop the links minted so far; the index of the account stays.
    fn clear(&self);

    /// Forget what the account holds, so the next lookup lists the folders again.
    fn clear_index(&self);

    /// What the index of the account holds.
    fn stats(&self) -> crate::library::Stats;
}

#[async_trait]
impl Resolver for crate::v115::V115 {
    fn effective_user_agent(&self, requested: &str) -> String {
        crate::v115::V115::effective_user_agent(self, requested)
    }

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

    fn clear_index(&self) {
        crate::v115::V115::clear_index(self)
    }

    fn stats(&self) -> crate::library::Stats {
        crate::v115::V115::library(self).stats()
    }
}
