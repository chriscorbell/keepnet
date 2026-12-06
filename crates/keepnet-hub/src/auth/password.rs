//! Argon2id password hashing (PHC string format, per-hash random salt).

use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use std::sync::OnceLock;

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow::anyhow!("hashing password: {e}"))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, stored: &str) -> bool {
    Argon2::default()
        .verify_password(password.as_bytes(), stored)
        .is_ok()
}

/// Hashes on the blocking pool (Argon2 is deliberately slow).
pub async fn hash_password_async(password: String) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || hash_password(&password)).await?
}

/// Verifies on the blocking pool.
pub async fn verify_password_async(password: String, stored: String) -> bool {
    tokio::task::spawn_blocking(move || verify_password(&password, &stored))
        .await
        .unwrap_or(false)
}

/// A valid hash of a random password, verified against when the username is
/// unknown so a miss costs the same time as a wrong password. Computing it
/// takes as long as a hash, so call [`dummy_hash_async`] from async code
/// (and [`warm_dummy_hash`] once at startup).
pub fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| {
        hash_password(&crate::util::random_token(24)).expect("hashing a random password")
    })
}

/// The dummy hash, computed on the blocking pool.
pub async fn dummy_hash_async() -> String {
    tokio::task::spawn_blocking(|| dummy_hash().to_string())
        .await
        .expect("dummy hash task")
}

/// Starts computing the dummy hash in the background so the first login with
/// an unknown username does not pay for it.
pub fn warm_dummy_hash() {
    tokio::task::spawn_blocking(|| {
        dummy_hash();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_verify_round_trip() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"), "{h}");
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not a hash"));
        assert_ne!(h, hash_password("correct horse battery").unwrap(), "salted");
    }
}
