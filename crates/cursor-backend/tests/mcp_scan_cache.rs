//! The MCP scan cache against Go's rules: fingerprint invalidation on
//! in-place edits, hits for a stable tree, invalidation for rescan.

use std::collections::HashMap;

use cursor_backend::mcp_scanner::*;

fn write_config(root: &std::path::Path, server_name: &str) {
    let dir = root.join(".cursor");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("mcp.json"),
        format!(
            r#"{{"mcpServers":{{"{server_name}":{{"command":"npx","args":["-y","{server_name}"]}}}}}}"#
        ),
    )
    .unwrap();
}

fn harness(name: &str) -> (std::path::PathBuf, String, String) {
    let base = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&base);
    let home = base.join("home");
    let ws = base.join("ws");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    write_config(&home, "alpha");
    (
        base,
        home.to_string_lossy().into_owned(),
        ws.to_string_lossy().into_owned(),
    )
}

fn settings() -> McpScanSettings {
    McpScanSettings {
        enabled: true,
        sources: None,
        disabled_servers: None,
    }
}

#[test]
fn a_second_scan_hits_the_cache() {
    let (base, home, ws) = harness("mcpscan-cache-hit");
    invalidate_scan_cache();
    let first = scan_configs_cached(Some(&home), &ws, &settings());
    let second = scan_configs_cached(Some(&home), &ws, &settings());
    assert_eq!(first.len(), 1);
    assert_eq!(first, second);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn an_in_place_edit_invalidates() {
    let (base, home, ws) = harness("mcpscan-cache-edit");
    invalidate_scan_cache();
    let first = scan_configs_cached(Some(&home), &ws, &settings());
    write_config(std::path::Path::new(&home), "beta");
    let second = scan_configs_cached(Some(&home), &ws, &settings());
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_eq!(first[0].identifier, "alpha");
    assert_eq!(
        second[0].identifier, "beta",
        "the edited scan replaces the cached one"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn invalidation_forces_a_rescan() {
    let (base, home, ws) = harness("mcpscan-cache-inv");
    invalidate_scan_cache();
    let first = scan_configs_cached(Some(&home), &ws, &settings());
    std::fs::remove_file(std::path::Path::new(&home).join(".cursor").join("mcp.json")).unwrap();
    invalidate_scan_cache();
    let second = scan_configs_cached(Some(&home), &ws, &settings());
    assert_eq!(first.len(), 1);
    assert!(second.is_empty(), "the rescan sees the deletion");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn the_fingerprint_covers_settings_and_files() {
    let (base, home, ws) = harness("mcpscan-cache-fp");
    let files = ordered_config_files(Some(&home), &ws);
    let on = scan_fingerprint(&files, &settings());
    let off = scan_fingerprint(
        &files,
        &McpScanSettings {
            enabled: false,
            ..settings()
        },
    );
    assert_ne!(on, off, "the enabled switch is in the key");
    assert!(on.starts_with("enabled|true\n"));
    assert!(on.contains("missing"), "absent tool configs stamp missing");
    let with_disabled = scan_fingerprint(
        &files,
        &McpScanSettings {
            disabled_servers: Some(HashMap::from([("Alpha".to_owned(), true)])),
            ..settings()
        },
    );
    assert!(
        with_disabled.contains("disabled|alpha|true\n"),
        "the switch keys are lowercased and sorted, got: {with_disabled}"
    );
    assert_ne!(on, with_disabled);
    let _ = std::fs::remove_dir_all(&base);
}
