//! The disk-KV reader against a real SQLite database, plus the pure
//! key/URI shapes against the Go construction.

use cursor_platform::disk_kv::{
    DISK_KV_BLOB_KEY_PREFIX, DISK_KV_QUERY_BATCH_SIZE, disk_kv_blob_keys, disk_kv_read_only_uri,
    read_disk_kv_blobs_from_path,
};

#[test]
fn keys_are_prefixed_lowercased_and_deduplicated() {
    let keys = disk_kv_blob_keys(&[
        "ABCD".to_owned(),
        "abcd".to_owned(),
        String::new(),
        "  ".to_owned(),
        " ef ".to_owned(),
    ]);
    assert_eq!(
        keys,
        vec![
            format!("{DISK_KV_BLOB_KEY_PREFIX}abcd"),
            format!("{DISK_KV_BLOB_KEY_PREFIX}ef"),
        ],
        "trim, lowercase, dedupe — in first-seen order"
    );
    assert!(disk_kv_blob_keys(&[]).is_empty());
}

#[test]
fn the_read_only_uri_matches_the_go_shape() {
    let uri = disk_kv_read_only_uri(std::path::Path::new("/home/u/state.vscdb"));
    assert_eq!(uri, "file:///home/u/state.vscdb?mode=ro");
    // Spaces and non-ASCII percent-encode; path punctuation stays raw.
    let uri = disk_kv_read_only_uri(std::path::Path::new("/a b/é+&.db"));
    assert_eq!(uri, "file:///a%20b/%C3%A9+&.db?mode=ro");
    if cfg!(windows) {
        let uri = disk_kv_read_only_uri(std::path::Path::new("C:\\Users\\u\\state.vscdb"));
        assert_eq!(
            uri, "file:///C:/Users/u/state.vscdb?mode=ro",
            "the drive letter must not become the host"
        );
    }
}

fn write_test_db(path: &std::path::Path, rows: &[(&str, &[u8])]) {
    let connection = rusqlite::Connection::open(path).unwrap();
    connection
        .execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);")
        .unwrap();
    for (key, value) in rows {
        connection
            .execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?, ?)",
                rusqlite::params![key, value],
            )
            .unwrap();
    }
}

#[test]
fn reads_round_trip_through_a_real_database() {
    let dir = std::env::temp_dir().join(format!("diskkv-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("state.vscdb");
    write_test_db(
        &db,
        &[
            (
                &format!("{DISK_KV_BLOB_KEY_PREFIX}aa11"),
                b"blob-one".as_slice(),
            ),
            (
                &format!("{DISK_KV_BLOB_KEY_PREFIX}bb22"),
                b"\x00\xffblob-two".as_slice(),
            ),
            ("unrelated-key", b"ignored".as_slice()),
        ],
    );
    let values = read_disk_kv_blobs_from_path(
        &db,
        &["aa11".to_owned(), "bb22".to_owned(), "missing".to_owned()],
    )
    .unwrap();
    assert_eq!(values.len(), 2, "missing ids are absent, not errors");
    assert_eq!(values["aa11"], b"blob-one");
    assert_eq!(values["bb22"], b"\x00\xffblob-two");
    // Keys in the map carry no prefix.
    assert!(!values.contains_key(&format!("{DISK_KV_BLOB_KEY_PREFIX}aa11")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ids_are_matched_case_insensitively_through_lowercase_keys() {
    let dir = std::env::temp_dir().join(format!("diskkv-case-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("state.vscdb");
    write_test_db(
        &db,
        &[(
            &format!("{DISK_KV_BLOB_KEY_PREFIX}cafe0123"),
            b"payload".as_slice(),
        )],
    );
    let values = read_disk_kv_blobs_from_path(&db, &["CAFE0123".to_owned()]).unwrap();
    assert_eq!(values.len(), 1);
    assert_eq!(values["cafe0123"], b"payload");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn batches_span_more_than_one_query_chunk() {
    let dir = std::env::temp_dir().join(format!("diskkv-batch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("state.vscdb");
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);")
        .unwrap();
    let count = DISK_KV_QUERY_BATCH_SIZE + 17;
    let mut ids = Vec::new();
    for index in 0..count {
        let id = format!("{index:064x}");
        connection
            .execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?, ?)",
                rusqlite::params![format!("{DISK_KV_BLOB_KEY_PREFIX}{id}"), [index as u8]],
            )
            .unwrap();
        ids.push(id);
    }
    drop(connection);
    let values = read_disk_kv_blobs_from_path(&db, &ids).unwrap();
    assert_eq!(values.len(), count, "every batch chunk contributes");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_empty_id_set_never_touches_the_database() {
    let values =
        read_disk_kv_blobs_from_path(std::path::Path::new("Z:/definitely/not/here.vscdb"), &[])
            .unwrap();
    assert!(values.is_empty());
}

#[test]
fn a_missing_database_is_an_error_not_a_panic() {
    let result = read_disk_kv_blobs_from_path(
        std::path::Path::new("Z:/definitely/not/here.vscdb"),
        &["aa".to_owned()],
    );
    assert!(result.is_err());
}
