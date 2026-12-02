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

    fn has_user_account(&self, _user_id: &str) -> bool {
        false
    }

    async fn resolve_for_user(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
        _user_id: Option<&str>,
    ) -> Result<String, String> {
        self.resolve(target, user_agent, fresh).await
    }

    async fn resolve_in_directory(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
        user_id: Option<&str>,
        _directory: Option<&str>,
    ) -> Result<String, String> {
        self.resolve_for_user(target, user_agent, fresh, user_id)
            .await
    }

    /// Drop the links minted so far; the index of the account stays.
    fn clear(&self);

    /// Forget what the account holds, so the next lookup lists the folders again.
    fn clear_index(&self);

    /// What the index of the account holds.
    fn stats(&self) -> crate::library::Stats;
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

    fn has_user_account(&self, user_id: &str) -> bool {
        self.has_user_account(user_id)
    }

    async fn resolve_for_user(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
        user_id: Option<&str>,
    ) -> Result<String, String> {
        crate::v115::V115::resolve_for_user(self, target, user_agent, fresh, user_id, None).await
    }

    async fn resolve_in_directory(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
        user_id: Option<&str>,
        directory: Option<&str>,
    ) -> Result<String, String> {
        crate::v115::V115::resolve_for_user(self, target, user_agent, fresh, user_id, directory)
            .await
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
