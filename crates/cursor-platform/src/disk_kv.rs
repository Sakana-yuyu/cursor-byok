//! Read-only access to the content-addressed blobs the Cursor client
//! keeps in its local `state.vscdb` (Go `internal/cursor/disk_kv.go`):
//! the `cursorDiskKV` table keyed `agentKv:blob:<sha256-hex>`. Missing
//! ids simply do not appear in the result; nothing here ever writes to
//! the client's database.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Go `diskKVBlobKeyPrefix`.
pub const DISK_KV_BLOB_KEY_PREFIX: &str = "agentKv:blob:";

/// Go `diskKVQueryBatchSize`: caps one IN query so the SQL stays short.
pub const DISK_KV_QUERY_BATCH_SIZE: usize = 300;

#[cfg(target_os = "linux")]
const STATE_DB_RELATIVE_PATH: &str = "Cursor/User/globalStorage/state.vscdb";
#[cfg(target_os = "macos")]
const STATE_DB_DARWIN_RELATIVE_PATH: &str =
    "Library/Application Support/Cursor/User/globalStorage/state.vscdb";
#[cfg(target_os = "linux")]
const STATE_DB_LINUX_RELATIVE_PATH: &str = ".config/Cursor/User/globalStorage/state.vscdb";

/// Go `resolveCursorStateDBPath`.
pub fn resolve_cursor_state_db_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "获取用户目录失败: no home directory".to_owned())?;
    #[cfg(target_os = "macos")]
    {
        Ok(home.join(STATE_DB_DARWIN_RELATIVE_PATH))
    }
    #[cfg(target_os = "windows")]
    {
        let app_data = std::env::var("APPDATA")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        Ok(app_data
            .join("Cursor")
            .join("User")
            .join("globalStorage")
            .join("state.vscdb"))
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(config) = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|value| !value.trim().is_empty())
        {
            Ok(PathBuf::from(config).join(STATE_DB_RELATIVE_PATH))
        } else {
            Ok(home.join(STATE_DB_LINUX_RELATIVE_PATH))
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err(format!("不支持的系统: {}", std::env::consts::OS))
    }
}

/// The deduplicated, lowercased keys a batch of ids reads (Go's key
/// preparation in `readCursorDiskKVBlobsFromPath`).
pub fn disk_kv_blob_keys(ids: &[String]) -> Vec<String> {
    let mut keys = Vec::with_capacity(ids.len());
    let mut seen = HashSet::with_capacity(ids.len());
    for id in ids {
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let key = format!("{}{}", DISK_KV_BLOB_KEY_PREFIX, id.to_lowercase());
        if seen.insert(key.clone()) {
            keys.push(key);
        }
    }
    keys
}

/// The `file:` URI a read-only open uses (Go `openCursorDiskKVReadOnly`):
/// Windows absolute paths gain the leading slash so the drive letter is
/// not parsed as a host. The escaping matches Go's `url.URL` in path
/// mode — unreserved bytes plus `$&+,/:;=@` stay raw.
pub fn disk_kv_read_only_uri(state_db_path: &Path) -> String {
    let mut uri_path = state_db_path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) && !uri_path.starts_with('/') {
        uri_path = format!("/{uri_path}");
    }
    let mut encoded = String::with_capacity(uri_path.len() + 16);
    for byte in uri_path.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'$'
            | b'&'
            | b'+'
            | b','
            | b'/'
            | b':'
            | b';'
            | b'='
            | b'@' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("file://{encoded}?mode=ro")
}

/// Go `ReadDiskKVBlobsFromPath`: batched read-only queries, missing ids
/// absent from the map, the prefix stripped back off the keys.
pub fn read_disk_kv_blobs_from_path(
    state_db_path: &Path,
    ids: &[String],
) -> Result<HashMap<String, Vec<u8>>, String> {
    let keys = disk_kv_blob_keys(ids);
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let uri = disk_kv_read_only_uri(state_db_path);
    let connection = rusqlite::Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|error| format!("打开 Cursor 状态库失败: {error}"))?;
    connection
        .busy_timeout(std::time::Duration::from_millis(2000))
        .map_err(|error| format!("设置 Cursor 状态库 busy_timeout 失败: {error}"))?;
    let mut values = HashMap::with_capacity(keys.len());
    for chunk in keys.chunks(DISK_KV_QUERY_BATCH_SIZE) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!("SELECT key, value FROM cursorDiskKV WHERE key IN ({placeholders})");
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| format!("查询 cursorDiskKV 失败: {error}"))?;
        let params: Vec<&dyn rusqlite::types::ToSql> = chunk
            .iter()
            .map(|key| key as &dyn rusqlite::types::ToSql)
            .collect();
        let mut rows = statement
            .query(params.as_slice())
            .map_err(|error| format!("查询 cursorDiskKV 失败: {error}"))?;
        while let Some(row) = rows
            .next()
            .map_err(|error| format!("遍历 cursorDiskKV 失败: {error}"))?
        {
            let key: String = row
                .get(0)
                .map_err(|error| format!("读取 cursorDiskKV 行失败: {error}"))?;
            let value: Vec<u8> = row
                .get(1)
                .map_err(|error| format!("读取 cursorDiskKV 行失败: {error}"))?;
            if let Some(id) = key.strip_prefix(DISK_KV_BLOB_KEY_PREFIX) {
                values.insert(id.to_owned(), value);
            }
        }
    }
    Ok(values)
}

/// Go `ReadDiskKVBlobs`: the platform default state database.
pub fn read_disk_kv_blobs(ids: &[String]) -> Result<HashMap<String, Vec<u8>>, String> {
    let path = resolve_cursor_state_db_path()?;
    read_disk_kv_blobs_from_path(&path, ids)
}
