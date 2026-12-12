use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use crate::config::Server;

static PASSWORD_CHECKS: Semaphore = Semaphore::const_new(4);

pub(crate) fn password_is_valid(password: &str) -> bool {
    password.chars().count() >= 12
        && password.len() <= 1024
        && password.trim() == password
        && !password.chars().any(char::is_control)
}

impl Server {
    pub(crate) fn migrate_admin_password(&mut self) -> Result<bool, String> {
        if self.admin_token.is_empty() {
            return Ok(false);
        }
        if self.admin_password_hash.is_empty() && !self.admin_token.trim().is_empty() {
            let password = std::mem::take(&mut self.admin_token);
            self.set_admin_password(&password)?;
        }
        self.admin_token.clear();
        Ok(true)
    }

    pub(crate) fn set_admin_password(&mut self, password: &str) -> Result<(), String> {
        self.admin_password_hash = Argon2::default()
            .hash_password(password.as_bytes())
            .map_err(|_| "无法生成管理员密码哈希")?
            .to_string();
        self.admin_token.clear();
        Ok(())
    }

    pub(crate) fn rotate_api_token(&mut self) -> Result<String, String> {
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|_| "无法生成 API 令牌")?;
        let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        self.admin_api_token_hash = format!("{:x}", Sha256::digest(token.as_bytes()));
        Ok(token)
    }

    pub(crate) fn api_token_matches(&self, supplied: &str) -> bool {
        self.admin_api_token_hash.len() == 64
            && supplied.len() == 64
            && bool::from(
                self.admin_api_token_hash
                    .as_bytes()
                    .ct_eq(format!("{:x}", Sha256::digest(supplied.as_bytes())).as_bytes()),
            )
    }
}

pub(crate) async fn verify_password(hash: String, password: String) -> Result<bool, ()> {
    let permit = PASSWORD_CHECKS.try_acquire().map_err(|_| ())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::new(&hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .map_err(|_| ())
}
