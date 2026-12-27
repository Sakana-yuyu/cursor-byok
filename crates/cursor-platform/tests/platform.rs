use cursor_platform::{
    appdata::{AppPaths, DesktopSettings},
    netproxy::{Snapshot, SystemProxy, parse_windows_override, parse_windows_server},
};
use url::Url;

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

#[test]
fn environment_proxy_wins_and_loopback_stays_direct() {
    let snapshot = Snapshot::resolve(
        |name| match name {
            "HTTPS_PROXY" => Some("user:secret@proxy.example:8080".into()),
            "NO_PROXY" => Some(".internal.example,10.0.0.0/8".into()),
            _ => None,
        },
        || panic!("system settings must not be read"),
    );

    let proxy = snapshot
        .proxy_for(&url("https://api.openai.com/v1"))
        .unwrap();
    assert_eq!(proxy.host_str(), Some("proxy.example"));
    for direct in [
        "https://localhost/x",
        "https://127.0.0.1:9000/",
        "https://[::1]/",
        "https://a.internal.example/",
        "https://10.1.2.3/",
        "http://api.openai.com/",
    ] {
        assert!(snapshot.proxy_for(&url(direct)).is_none(), "{direct}");
    }
    let status = snapshot.status();
    assert!(status.using_env_proxy);
    assert_eq!(status.https_proxy, "http://proxy.example:8080");
    assert!(!status.description.contains("secret"));
}

#[test]
fn system_bypass_rules_apply() {
    let (http, https, socks) = parse_windows_server("127.0.0.1:7890");
    let (bypass, exclude_simple) = parse_windows_override("*.corp.example;192.168.*;<local>");
    let snapshot = Snapshot::resolve(
        |_| None,
        || SystemProxy {
            http,
            https,
            socks,
            bypass,
            exclude_simple,
            ..SystemProxy::default()
        },
    );

    assert!(
        snapshot
            .proxy_for(&url("https://api.anthropic.com/"))
            .is_some()
    );
    for direct in [
        "https://x.corp.example/",
        "http://192.168.1.4/",
        "http://nas/",
    ] {
        assert!(snapshot.proxy_for(&url(direct)).is_none(), "{direct}");
    }
}

#[test]
fn legacy_directory_is_migrated_and_settings_round_trip() {
    let home = std::env::temp_dir().join(format!("cursor-appdata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let legacy = home.join(".cursor-local-assistant");
    std::fs::create_dir_all(legacy.join("rules/nested")).unwrap();
    std::fs::write(legacy.join("config.yaml"), "a: 1").unwrap();
    std::fs::write(legacy.join("rules/nested/r.md"), "rule").unwrap();
    let isolated = AppPaths::isolated(&home);
    isolated.ensure().unwrap();
    assert_eq!(isolated.root(), home.join(".cursor-byok-rust"));
    assert!(!isolated.config_file().exists());
    let paths = AppPaths::under(&home);

    paths.ensure().unwrap();

    assert_eq!(
        std::fs::read_to_string(paths.config_file()).unwrap(),
        "a: 1"
    );
    assert!(paths.rules_root().join("nested/r.md").is_file());
    assert!(legacy.join("config.yaml").is_file());
    std::fs::write(paths.config_file(), "a: 2").unwrap();
    paths.ensure().unwrap();
    assert_eq!(
        std::fs::read_to_string(paths.config_file()).unwrap(),
        "a: 2"
    );

    assert_eq!(
        paths.load_desktop_settings().unwrap(),
        DesktopSettings::default()
    );
    let settings = DesktopSettings { silent_start: true };
    paths.save_desktop_settings(settings).unwrap();
    paths.save_desktop_settings(settings).unwrap();
    assert_eq!(paths.load_desktop_settings().unwrap(), settings);
    std::fs::remove_dir_all(home).unwrap();
}
