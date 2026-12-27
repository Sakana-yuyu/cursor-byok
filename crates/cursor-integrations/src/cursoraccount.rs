//! Cursor multi-account store and login/switch flows (Go `internal/cursoraccount`).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorAccount {
    pub id: String,
    pub email: String,
    pub auth_id: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub current: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorAccountSummary {
    pub id: String,
    pub email: String,
    pub auth_id: String,
    pub tags: Vec<String>,
    pub current: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorAccountStatus {
    pub state: String,
    pub auth_id: String,
    pub email: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportAccountRequest {
    pub mode: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmationTicket {
    pub confirmation_token: String,
    pub summary: String,
    pub account_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginSessionStatus {
    pub session_id: String,
    pub state: String,
    pub login_url: String,
    pub error: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    accounts: Vec<CursorAccount>,
}

pub struct AccountStore {
    path: PathBuf,
    lock: Mutex<()>,
    pending_confirmations: Mutex<HashMap<String, Vec<String>>>,
    login_sessions: Mutex<HashMap<String, LoginSessionStatus>>,
}

impl AccountStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
            pending_confirmations: Mutex::new(HashMap::new()),
            login_sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn status(&self) -> CursorAccountStatus {
        let accounts = self.read_all();
        if let Some(cur) = accounts.iter().find(|a| a.current) {
            CursorAccountStatus {
                state: "signed_in".into(),
                auth_id: cur.auth_id.clone(),
                email: cur.email.clone(),
                error: String::new(),
            }
        } else {
            CursorAccountStatus {
                state: "signed_out".into(),
                ..Default::default()
            }
        }
    }

    pub fn list(&self) -> Vec<CursorAccountSummary> {
        self.read_all()
            .into_iter()
            .map(|a| CursorAccountSummary {
                id: a.id,
                email: a.email,
                auth_id: a.auth_id,
                tags: a.tags,
                current: a.current,
                created_at: a.created_at,
                updated_at: a.updated_at,
            })
            .collect()
    }

    pub fn import(&self, req: ImportAccountRequest) -> Result<CursorAccountSummary, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut accounts = self.read_all_unlocked();
        let now = now_secs();
        let id = format!("acct-{}", random_hex(8));
        let email = if req.email.trim().is_empty() {
            format!("{id}@cursor.local")
        } else {
            req.email.trim().to_string()
        };
        let current = accounts.is_empty();
        let account = CursorAccount {
            id: id.clone(),
            email: email.clone(),
            auth_id: format!("auth_{}", short_hash(&email)),
            access_token: req.access_token,
            refresh_token: req.refresh_token,
            tags: req.tags,
            current,
            created_at: now,
            updated_at: now,
        };
        let summary = CursorAccountSummary {
            id: account.id.clone(),
            email: account.email.clone(),
            auth_id: account.auth_id.clone(),
            tags: account.tags.clone(),
            current: account.current,
            created_at: account.created_at,
            updated_at: account.updated_at,
        };
        accounts.push(account);
        self.write_all_unlocked(&accounts)?;
        Ok(summary)
    }

    pub fn set_current(&self, account_id: &str) -> Result<CursorAccountStatus, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut accounts = self.read_all_unlocked();
        let mut found = false;
        for a in &mut accounts {
            if a.id == account_id {
                a.current = true;
                a.updated_at = now_secs();
                found = true;
            } else {
                a.current = false;
            }
        }
        if !found {
            return Err(format!("account not found: {account_id}"));
        }
        self.write_all_unlocked(&accounts)?;
        drop(_guard);
        Ok(self.status())
    }

    pub fn update_tags(
        &self,
        account_id: &str,
        tags: Vec<String>,
    ) -> Result<CursorAccountSummary, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut accounts = self.read_all_unlocked();
        let target = accounts
            .iter_mut()
            .find(|a| a.id == account_id)
            .ok_or_else(|| format!("account not found: {account_id}"))?;
        target.tags = tags;
        target.updated_at = now_secs();
        let summary = CursorAccountSummary {
            id: target.id.clone(),
            email: target.email.clone(),
            auth_id: target.auth_id.clone(),
            tags: target.tags.clone(),
            current: target.current,
            created_at: target.created_at,
            updated_at: target.updated_at,
        };
        self.write_all_unlocked(&accounts)?;
        Ok(summary)
    }

    pub fn delete(&self, account_ids: &[String]) -> Result<usize, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut accounts = self.read_all_unlocked();
        let before = accounts.len();
        accounts.retain(|a| !account_ids.iter().any(|id| id == &a.id));
        let removed = before - accounts.len();
        self.write_all_unlocked(&accounts)?;
        Ok(removed)
    }

    pub fn disconnect(&self) -> Result<CursorAccountStatus, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut accounts = self.read_all_unlocked();
        for a in &mut accounts {
            a.current = false;
        }
        self.write_all_unlocked(&accounts)?;
        drop(_guard);
        Ok(self.status())
    }

    pub fn prepare_confirmation(
        &self,
        account_ids: Vec<String>,
        summary: String,
    ) -> ConfirmationTicket {
        let token = format!("confirm-{}", random_hex(12));
        self.pending_confirmations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), account_ids.clone());
        ConfirmationTicket {
            confirmation_token: token,
            summary,
            account_ids,
        }
    }

    pub fn take_confirmation(&self, token: &str) -> Result<Vec<String>, String> {
        self.pending_confirmations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token)
            .ok_or_else(|| "invalid or expired confirmation token".into())
    }

    pub fn execute_recovery_export(&self, token: &str) -> Result<String, String> {
        let ids = self.take_confirmation(token)?;
        let accounts: Vec<CursorAccount> = self
            .read_all()
            .into_iter()
            .filter(|a| ids.is_empty() || ids.contains(&a.id))
            .collect();
        serde_json::to_string_pretty(&accounts).map_err(|e| e.to_string())
    }

    /// Switches the active account and writes its credentials into Cursor's `state.vscdb`
    /// (`ItemTable` keys `cursorAuth/cachedEmail`, `cursorAuth/accessToken`, `cursorAuth/refreshToken`).
    pub fn execute_client_switch(
        &self,
        token: &str,
        state_db_path: Option<&Path>,
    ) -> Result<CursorAccountStatus, String> {
        let ids = self.take_confirmation(token)?;
        let target_id = ids
            .first()
            .ok_or_else(|| "no account selected for client switch".to_string())?;
        let account = self
            .read_all()
            .into_iter()
            .find(|a| &a.id == target_id)
            .ok_or_else(|| format!("account not found: {target_id}"))?;
        if let Some(db_path) = state_db_path
            && db_path.is_file()
        {
            write_cursor_client_account_to_state_db(
                db_path,
                &account.email,
                &account.access_token,
                &account.refresh_token,
            )?;
        }
        self.set_current(target_id)
    }

    pub fn begin_login(&self) -> LoginSessionStatus {
        let id = format!("login-{}", random_hex(8));
        let status = LoginSessionStatus {
            session_id: id.clone(),
            state: "pending".into(),
            login_url: format!("https://www.cursor.com/loginDeepControl?challenge={id}"),
            error: String::new(),
        };
        self.login_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, status.clone());
        status
    }

    pub fn login_status(&self, session_id: &str) -> LoginSessionStatus {
        self.login_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| LoginSessionStatus {
                session_id: session_id.to_string(),
                state: "not_found".into(),
                ..Default::default()
            })
    }

    pub fn cancel_login(&self, session_id: &str) -> LoginSessionStatus {
        let mut sessions = self
            .login_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let status = LoginSessionStatus {
            session_id: session_id.to_string(),
            state: "canceled".into(),
            ..Default::default()
        };
        sessions.insert(session_id.to_string(), status.clone());
        status
    }

    fn read_all(&self) -> Vec<CursorAccount> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.read_all_unlocked()
    }

    fn read_all_unlocked(&self) -> Vec<CursorAccount> {
        fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice::<StoreFile>(&b).ok())
            .map(|f| f.accounts)
            .unwrap_or_default()
    }

    fn write_all_unlocked(&self, accounts: &[CursorAccount]) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let body = serde_json::to_vec_pretty(&StoreFile {
            accounts: accounts.to_vec(),
        })
        .map_err(|e| e.to_string())?;
        fs::write(&self.path, body).map_err(|e| e.to_string())
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn random_hex(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn short_hash(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())[..12].to_string()
}

/// Atomically updates Cursor's `ItemTable` authentication keys inside `state.vscdb`.
pub fn write_cursor_client_account_to_state_db(
    state_db_path: &Path,
    email: &str,
    access_token: &str,
    refresh_token: &str,
) -> Result<(), String> {
    let mut conn = rusqlite::Connection::open(state_db_path)
        .map_err(|e| format!("open state.vscdb failed: {e}"))?;
    let tx = conn
        .transaction()
        .map_err(|e| format!("begin state.vscdb tx failed: {e}"))?;
    tx.execute(
        "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
        [],
    )
    .map_err(|e| format!("ensure ItemTable failed: {e}"))?;
    let pairs = [
        ("cursorAuth/cachedEmail", email),
        ("cursorAuth/accessToken", access_token),
        ("cursorAuth/refreshToken", refresh_token),
        ("cursorAuth/cachedSignUpType", "Auth_0"),
    ];
    for (k, v) in pairs {
        if !v.is_empty() {
            tx.execute(
                "INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?1, ?2)",
                rusqlite::params![k, v],
            )
            .map_err(|e| format!("write {k} failed: {e}"))?;
        }
    }
    tx.commit()
        .map_err(|e| format!("commit state.vscdb tx failed: {e}"))
}
