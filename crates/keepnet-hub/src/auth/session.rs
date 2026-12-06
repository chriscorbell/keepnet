//! Browser sessions: random 32-byte tokens, stored only as SHA-256 hashes.

use crate::util::{random_token, sha256_hex};
use keepnet_proto::routes::SESSION_COOKIE;
use rusqlite::{Connection, OptionalExtension, params};

pub const SESSION_MS: i64 = 30 * 24 * 3600 * 1000;
/// A used session is re-extended once its expiry is this far from "full".
pub const RENEW_AFTER_MS: i64 = 3600 * 1000;
pub const COOKIE_MAX_AGE_SECS: i64 = SESSION_MS / 1000;

/// A resolved, valid session.
#[derive(Debug, Clone)]
pub struct Session {
    pub token_hash: String,
    pub user_id: i64,
    pub username: String,
    /// Expiry was just extended; the response must re-send the cookie.
    pub renewed: bool,
    /// The raw token, kept so the cookie can be re-sent on renewal.
    pub token: String,
}

/// Creates a session and returns the raw token (shown once, in the cookie).
pub fn create(
    conn: &Connection,
    user_id: i64,
    user_agent: &str,
    ip: &str,
    now: i64,
) -> rusqlite::Result<String> {
    let token = random_token(32);
    conn.execute(
        "INSERT INTO sessions(token_hash, user_id, created_at, last_used_at, expires_at, user_agent, ip) \
         VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6)",
        params![
            sha256_hex(&token),
            user_id,
            now,
            now + SESSION_MS,
            user_agent.chars().take(300).collect::<String>(),
            ip
        ],
    )?;
    Ok(token)
}

/// Resolves a raw token. Expired sessions are deleted and read as absent.
/// A session whose expiry was last extended more than an hour ago is
/// extended to `now + 30 days` (sliding renewal).
pub fn lookup(conn: &Connection, token: &str, now: i64) -> rusqlite::Result<Option<Session>> {
    let token_hash = sha256_hex(token);
    let row: Option<(i64, String, i64)> = conn
        .query_row(
            "SELECT s.user_id, u.username, s.expires_at FROM sessions s \
             JOIN users u ON u.id = s.user_id WHERE s.token_hash = ?1",
            [&token_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((user_id, username, expires_at)) = row else {
        return Ok(None);
    };
    if expires_at <= now {
        conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [&token_hash])?;
        return Ok(None);
    }
    let renewed = expires_at < now + SESSION_MS - RENEW_AFTER_MS;
    if renewed {
        conn.execute(
            "UPDATE sessions SET expires_at = ?2, last_used_at = ?3 WHERE token_hash = ?1",
            params![token_hash, now + SESSION_MS, now],
        )?;
    }
    Ok(Some(Session {
        token_hash,
        user_id,
        username,
        renewed,
        token: token.to_string(),
    }))
}

pub fn delete(conn: &Connection, token_hash: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash])?;
    Ok(())
}

pub fn delete_all_for_user(conn: &Connection, user_id: i64) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM sessions WHERE user_id = ?1", [user_id])
}

pub fn purge_expired(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])
}

/// The `Set-Cookie` value that stores a session token.
pub fn set_cookie(token: &str, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={COOKIE_MAX_AGE_SECS}{}",
        if secure { "; Secure" } else { "" }
    )
}

/// The `Set-Cookie` value that removes the session cookie.
pub fn clear_cookie(secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{}",
        if secure { "; Secure" } else { "" }
    )
}

/// Finds the session token in a `Cookie` request header value.
pub fn token_from_cookie_header(header: &str) -> Option<&str> {
    header.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == SESSION_COOKIE && !value.is_empty()).then_some(value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn db_with_user() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        (dir, db)
    }

    #[tokio::test]
    async fn create_lookup_renew_expire_delete() {
        let (_d, db) = db_with_user();
        let (token, hash) = db
            .call(|c| {
                c.execute(
                    "INSERT INTO users(username, password_hash, created_at) VALUES ('owner', 'x', 0)",
                    [],
                )?;
                let t = create(c, 1, "ua", "1.2.3.4", 1_000)?;
                let h = sha256_hex(&t);
                Ok((t, h))
            })
            .await
            .unwrap();
        // Stored hashed, not raw.
        let stored: String = db
            .call(|c| c.query_row("SELECT token_hash FROM sessions", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(stored, hash);
        assert_ne!(stored, token);

        let t2 = token.clone();
        let s = db
            .call(move |c| lookup(c, &t2, 1_000 + 60_000))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(s.username, "owner");
        assert!(!s.renewed, "used within the hour: no renewal");

        let t2 = token.clone();
        let later = 1_000 + 2 * 3_600_000;
        let s = db
            .call(move |c| lookup(c, &t2, later))
            .await
            .unwrap()
            .unwrap();
        assert!(s.renewed);
        let expires: i64 = db
            .call(|c| c.query_row("SELECT expires_at FROM sessions", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(expires, later + SESSION_MS);

        let t2 = token.clone();
        let far = later + SESSION_MS + 1;
        assert!(
            db.call(move |c| lookup(c, &t2, far))
                .await
                .unwrap()
                .is_none()
        );
        let n: i64 = db
            .call(|c| c.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(n, 0, "expired session removed");
        assert!(db.call(|c| lookup(c, "bogus", 5)).await.unwrap().is_none());
    }

    #[test]
    fn cookie_strings() {
        let c = set_cookie("tok", true);
        assert_eq!(
            c,
            "keepnet_session=tok; HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000; Secure"
        );
        assert!(!set_cookie("tok", false).contains("Secure"));
        assert!(clear_cookie(false).contains("Max-Age=0"));
        assert_eq!(
            token_from_cookie_header("a=1; keepnet_session=abc; b=2"),
            Some("abc")
        );
        assert_eq!(token_from_cookie_header("keepnet_session="), None);
        assert_eq!(token_from_cookie_header("other=1"), None);
    }
}
