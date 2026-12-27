use std::{fs, path::PathBuf, sync::Arc};

use cursor_platform::certs::{CertError, CertificateAuthority};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cursor-certs-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn reuses_the_ca_and_issues_verifiable_leaves() {
    let dir = scratch("reuse");
    let (cert, key) = (dir.join("ca.crt"), dir.join("ca.key"));

    let first = CertificateAuthority::load_or_create(&cert, &key).unwrap();
    let again = CertificateAuthority::load_or_create(&cert, &key).unwrap();
    assert_eq!(first.cert_pem(), again.cert_pem());
    assert!(
        fs::read_to_string(&key)
            .unwrap()
            .contains("RSA PRIVATE KEY")
    );

    let leaf = again.leaf_for("api2.cursor.sh:443").unwrap();
    assert!(Arc::ptr_eq(
        &leaf,
        &again.leaf_for("api2.cursor.sh").unwrap()
    ));

    let (_, ca) = x509_parser::parse_x509_certificate(&leaf.chain[1]).unwrap();
    let (_, parsed) = x509_parser::parse_x509_certificate(&leaf.chain[0]).unwrap();
    assert_eq!(parsed.issuer(), ca.subject());
    parsed
        .verify_signature(Some(ca.public_key()))
        .expect("leaf signed by CA");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn half_a_pair_is_reported_and_never_overwritten() {
    let dir = scratch("incomplete");
    let (cert, key) = (dir.join("ca.crt"), dir.join("ca.key"));
    CertificateAuthority::load_or_create(&cert, &key).unwrap();
    let original = fs::read_to_string(&cert).unwrap();
    fs::remove_file(&key).unwrap();

    let error = CertificateAuthority::load_or_create(&cert, &key).unwrap_err();
    assert!(matches!(
        error,
        CertError::Incomplete {
            cert_exists: true,
            ..
        }
    ));
    assert_eq!(fs::read_to_string(&cert).unwrap(), original);

    let repaired = CertificateAuthority::repair(&cert, &key).unwrap();
    assert!(repaired.repaired_at.is_some());
    assert_ne!(repaired.cert_pem(), original);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_mismatched_pair_is_backed_up_and_replaced() {
    let dir = scratch("mismatch");
    let other = scratch("mismatch-other");
    let (cert, key) = (dir.join("ca.crt"), dir.join("ca.key"));
    CertificateAuthority::load_or_create(&cert, &key).unwrap();
    CertificateAuthority::load_or_create(&other.join("ca.crt"), &other.join("ca.key")).unwrap();
    fs::copy(other.join("ca.crt"), &cert).unwrap();

    let authority = CertificateAuthority::load_or_create(&cert, &key).unwrap();

    assert!(authority.repaired_at.is_some());
    let backups = fs::read_dir(&dir)
        .unwrap()
        .filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().ends_with(".bak")
        })
        .count();
    assert_eq!(backups, 2);
    fs::remove_dir_all(dir).unwrap();
    fs::remove_dir_all(other).unwrap();
}

/// Upgrading users keep their trusted CA. Run with a CA written by the Go app:
/// `CURSOR_GO_CA_DIR=<dir> cargo test -p cursor-platform -- --ignored`.
#[test]
#[ignore = "needs CA files produced by the Go implementation"]
fn loads_a_ca_written_by_the_go_app_unchanged() {
    let dir = PathBuf::from(std::env::var_os("CURSOR_GO_CA_DIR").expect("CURSOR_GO_CA_DIR"));
    let original = fs::read_to_string(dir.join("ca.crt")).unwrap();

    let authority =
        CertificateAuthority::load_or_create(&dir.join("ca.crt"), &dir.join("ca.key")).unwrap();

    assert!(authority.repaired_at.is_none(), "Go CA was rejected");
    assert_eq!(authority.cert_pem(), original);
    let leaf = authority.leaf_for("api2.cursor.sh").unwrap();
    let (_, ca) = x509_parser::parse_x509_certificate(&leaf.chain[1]).unwrap();
    let (_, parsed) = x509_parser::parse_x509_certificate(&leaf.chain[0]).unwrap();
    assert_eq!(parsed.issuer(), ca.subject());
    parsed.verify_signature(Some(ca.public_key())).unwrap();
}
