use std::cmp::Ordering;

use cursor_backend::config::default_config;
use cursor_integrations::configprofile::ProfileStore;
use cursor_integrations::cursor;
use cursor_integrations::cursoraccount::{AccountStore, ImportAccountRequest};
use cursor_integrations::updater::compare_semver;

#[test]
fn cursor_launch_is_scoped_and_accepts_336_installations() {
    use cursor_integrations::cursorcapabilities;
    use std::fs;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Cursor.exe");
    let app = root.path().join("resources/app");
    fs::create_dir_all(app.join("molten/dist/engine")).unwrap();
    fs::write(&path, []).unwrap();
    fs::write(app.join("product.json"), r#"{"version":"3.36.4"}"#).unwrap();
    fs::write(app.join("molten/dist/engine/engine.cjs"), []).unwrap();
    let scan = cursorcapabilities::scan_path(path.to_str().unwrap());
    assert!(scan.detected && scan.supports_grok_build);
    assert_eq!(scan.version, "3.36.4");
    assert!(cursor::resolve_cursor_path("不存在/Cursor.exe").is_none());

    let ca = root.path().join("test.crt");
    fs::write(&ca, []).unwrap();
    let dir = root.path().to_str().unwrap();
    let addr = "127.0.0.1:18080".parse().unwrap();
    let cmd = cursor::launch_command(&path, dir, Some((addr, &ca))).unwrap();
    assert_eq!(cmd.get_program(), path);
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), [root.path()]);
    let env: std::collections::HashMap<_, _> = cmd.get_envs().collect();
    let key = std::ffi::OsStr::new("HTTPS_PROXY");
    assert_eq!(env[key].unwrap(), "http://127.0.0.1:18080");
    assert_eq!(
        env[std::ffi::OsStr::new("NODE_EXTRA_CA_CERTS")].unwrap(),
        ca
    );
    assert!(
        cursor::launch_command(&path, "", None)
            .unwrap()
            .get_envs()
            .next()
            .is_none()
    );
    for bad in ["127.0.0.1:0", "192.0.2.1:18080", "0.0.0.0:8080"] {
        assert!(cursor::launch_command(&path, "", Some((bad.parse().unwrap(), &ca))).is_err());
    }
    assert!(cursor::launch_command(&path, "--help", None).is_err());
}

#[test]
fn account_store_lifecycle_and_confirmation_tokens() {
    let dir = std::env::temp_dir().join(format!("cursor-int-acct-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = AccountStore::new(dir.join("accounts.json"));

    assert_eq!(store.status().state, "signed_out");
    let a1 = store
        .import(ImportAccountRequest {
            mode: "token".into(),
            email: "a@example.com".into(),
            access_token: "tok-1".into(),
            ..Default::default()
        })
        .expect("import");
    assert!(a1.current);
    assert_eq!(store.status().state, "signed_in");
    assert_eq!(store.status().email, "a@example.com");

    let updated = store
        .update_tags(&a1.id, vec!["work".into()])
        .expect("update tags");
    assert_eq!(updated.tags, vec!["work"]);

    let ticket = store.prepare_confirmation(vec![a1.id.clone()], "export".into());
    let exported = store
        .execute_recovery_export(&ticket.confirmation_token)
        .expect("export");
    assert!(exported.contains("a@example.com"));

    let removed = store.delete(&[a1.id]).expect("delete");
    assert_eq!(removed, 1);
    assert!(store.list().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn config_profile_store_save_apply_export_import() {
    let dir = std::env::temp_dir().join(format!("cursor-int-prof-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ProfileStore::new(&dir);

    let saved = store
        .save_current("Work", "Work preset", default_config())
        .expect("save");
    assert_eq!(store.list().len(), 1);

    let json = store.export_json(&saved.id).expect("export");
    let imported = store.import_json(&json).expect("import");
    assert_eq!(imported.name, "Work");
    assert_eq!(store.list().len(), 2);

    let ticket = store.prepare_apply(&saved.id).expect("prepare apply");
    let applied = store
        .take_apply_profile(&ticket.confirmation_token)
        .expect("apply");
    assert_eq!(applied.id, saved.id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn semver_ordering_handles_v_prefix_and_prerelease() {
    assert_eq!(compare_semver("v1.2.3", "1.2.3"), Ordering::Equal);
    assert_eq!(compare_semver("v1.2.4", "v1.2.3"), Ordering::Greater);
    assert_eq!(compare_semver("0.9.9", "1.0.0"), Ordering::Less);
    assert_eq!(compare_semver("v1.0.30-rc.1", "1.0.30"), Ordering::Less);
    assert_eq!(compare_semver("v1.0.30+2", "1.0.30+1"), Ordering::Equal);
}

#[test]
fn grokpicker_computeruse_capabilities_and_debugreport_work() {
    assert_eq!(
        cursor_integrations::computeruse::normalize_mode("browser"),
        "browser"
    );
    assert_eq!(
        cursor_integrations::computeruse::normalize_mode("other"),
        "desktop"
    );

    let mut cfg = default_config();
    cfg.routing.grok_build_chat_picker = true;
    cfg.routing.grok_build_profile = "local".into();
    cfg.routing.grok_build_local_model_id = "m1".into();
    cfg.model_adapters
        .push(cursor_backend::config::ModelAdapterConfig {
            id: "m1".into(),
            display_name: "Sonnet".into(),
            kind: "anthropic".into(),
            model_id: "claude-sonnet-4-5".into(),
            ..Default::default()
        });
    let panel = cursor_integrations::grokpicker::build_panel_state(&cfg);
    assert!(panel.enabled);
    assert_eq!(panel.items.len(), 1);
    assert!(panel.items[0].selected);

    let report = cursor_integrations::debugreport::build_report(
        "0.1.0",
        &cfg,
        std::path::Path::new("nonexistent-usage.json"),
    );
    assert_eq!(report.app_version, "0.1.0");
    assert_eq!(report.config_summary["adapterCount"], 1);
}

#[test]
fn cursor_client_account_switch_writes_state_vscdb_item_table() {
    let dir = std::env::temp_dir().join(format!("cursor-int-vscdb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("state.vscdb");
    // Create empty sqlite file so execute_client_switch detects it.
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    drop(conn);

    let store = AccountStore::new(dir.join("accounts.json"));
    let acct = store
        .import(ImportAccountRequest {
            mode: "token".into(),
            email: "switch@example.com".into(),
            access_token: "access-xyz".into(),
            refresh_token: "refresh-xyz".into(),
            ..Default::default()
        })
        .expect("import");
    let ticket = store.prepare_confirmation(vec![acct.id.clone()], "switch".into());
    let status = store
        .execute_client_switch(&ticket.confirmation_token, Some(&db_path))
        .expect("switch");
    assert_eq!(status.email, "switch@example.com");

    let verify = rusqlite::Connection::open(&db_path).unwrap();
    let email: String = verify
        .query_row(
            "SELECT value FROM ItemTable WHERE key = 'cursorAuth/cachedEmail'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let token: String = verify
        .query_row(
            "SELECT value FROM ItemTable WHERE key = 'cursorAuth/accessToken'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(email, "switch@example.com");
    assert_eq!(token, "access-xyz");

    drop(verify);
    let _ = std::fs::remove_dir_all(&dir);
}
