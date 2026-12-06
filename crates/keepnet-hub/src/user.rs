//! Owner account management used by the `user set-password` command.

use crate::audit;
use crate::auth::password::hash_password_async;
use crate::auth::session;
use crate::config::Config;
use crate::db::Db;
use crate::util::now_ms;
use anyhow::{Result, bail};
use keepnet_proto::api::MIN_PASSWORD_LEN;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

/// Username used when none is given and no owner exists yet.
pub const DEFAULT_USERNAME: &str = "owner";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetPasswordOutcome {
    /// The owner didn't exist and was created.
    pub created: bool,
    pub username: String,
    /// Sessions that were ended (0 for a new owner).
    pub sessions_ended: usize,
}

/// Opens the hub database from `config` and sets the owner's password.
pub async fn set_owner_password(
    config: &Config,
    username: Option<&str>,
    password: &str,
) -> Result<SetPasswordOutcome> {
    let db = Db::open(&config.db_path())?;
    set_owner_password_in(&db, username, password).await
}

/// Creates the owner if none exists; otherwise changes the owner's password
/// (and the username, when a different one is given) and signs out every
/// session. Records an audit entry with actor `cli`.
pub async fn set_owner_password_in(
    db: &Db,
    username: Option<&str>,
    password: &str,
) -> Result<SetPasswordOutcome> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        bail!("password must be at least {MIN_PASSWORD_LEN} characters");
    }
    let username = username.map(str::trim).filter(|u| !u.is_empty());
    if let Some(u) = username
        && (u.chars().count() > 64 || u.chars().any(char::is_control))
    {
        bail!("username must be 1 to 64 characters without control characters");
    }
    let hash = hash_password_async(password.to_string()).await?;
    let wanted = username.map(str::to_string);
    let now = now_ms();
    let outcome = db
        .call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: Option<(i64, String)> = tx
                .query_row("SELECT id, username FROM users ORDER BY id LIMIT 1", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let out = match existing {
                None => {
                    let name = wanted.unwrap_or_else(|| DEFAULT_USERNAME.to_string());
                    tx.execute(
                        "INSERT INTO users(username, password_hash, created_at) VALUES (?1, ?2, ?3)",
                        params![name, hash, now],
                    )?;
                    audit::insert(&tx, "cli", "auth.owner_created", &name, "ok", "")?;
                    SetPasswordOutcome { created: true, username: name, sessions_ended: 0 }
                }
                Some((id, current)) => {
                    let name = wanted.unwrap_or(current.clone());
                    tx.execute(
                        "UPDATE users SET password_hash = ?2, username = ?3 WHERE id = ?1",
                        params![id, hash, name],
                    )?;
                    let ended = session::delete_all_for_user(&tx, id)?;
                    let detail = if name != current {
                        format!("renamed from {current}; {ended} sessions ended")
                    } else {
                        format!("{ended} sessions ended")
                    };
                    audit::insert(&tx, "cli", "auth.password_set", &name, "ok", &detail)?;
                    SetPasswordOutcome { created: false, username: name, sessions_ended: ended }
                }
            };
            tx.commit()?;
            Ok(out)
        })
        .await?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::password::verify_password;

    #[tokio::test]
    async fn creates_then_updates_and_signs_out() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("k.db")).unwrap();
        assert!(set_owner_password_in(&db, None, "short").await.is_err());

        let out = set_owner_password_in(&db, Some("owner"), "first-password-1")
            .await
            .unwrap();
        assert_eq!(
            out,
            SetPasswordOutcome {
                created: true,
                username: "owner".into(),
                sessions_ended: 0
            }
        );

        // Two sessions exist; changing the password ends them.
        db.call(|c| {
            session::create(c, 1, "ua", "ip", 1)?;
            session::create(c, 1, "ua", "ip", 1)?;
            Ok(())
        })
        .await
        .unwrap();
        let out = set_owner_password_in(&db, None, "second-password-2")
            .await
            .unwrap();
        assert_eq!(
            out,
            SetPasswordOutcome {
                created: false,
                username: "owner".into(),
                sessions_ended: 2
            }
        );
        let (hash, n): (String, i64) = db
            .call(|c| {
                Ok((
                    c.query_row("SELECT password_hash FROM users", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?,
                ))
            })
            .await
            .unwrap();
        assert!(verify_password("second-password-2", &hash));
        assert!(!verify_password("first-password-1", &hash));
        assert_eq!(n, 0);

        let actions: Vec<String> = db
            .call(|c| audit::list(c, 10, None))
            .await
            .unwrap()
            .into_iter()
            .map(|e| format!("{}:{}", e.actor, e.action))
            .collect();
        assert_eq!(actions, ["cli:auth.password_set", "cli:auth.owner_created"]);
    }
}
