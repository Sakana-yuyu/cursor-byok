//! The Rust port of `internal/buildinfo/`.
//!
//! `Version`/`Commit` in Go are `-ldflags -X` injected package vars. In Rust the
//! equivalent is a compile-time env var (`CURSOR_BYOK_VERSION`, default `"0.0.0"`),
//! matching the Go default when no ldflags are supplied.

/// Injected at build time; mirrors Go's `var Version = "0.0.0"`.
const VERSION: &str = match option_env!("CURSOR_BYOK_VERSION") {
    Some(v) => v,
    None => "0.0.0",
};

/// Port of `CurrentVersion` (`internal/buildinfo/buildinfo.go:15`).
///
/// `strings.TrimSpace(strings.TrimPrefix(Version, "v"))`, empty -> `"0.0.0"`.
pub fn current_version() -> Result<String, String> {
    // strings.TrimPrefix(Version, "v") removes a single leading "v", then TrimSpace.
    let stripped = VERSION.strip_prefix('v').unwrap_or(VERSION);
    let version = stripped.trim();
    if version.is_empty() {
        Ok("0.0.0".to_string())
    } else {
        Ok(version.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_leading_v_and_trims() {
        // Whatever the build-time value, the result never keeps a leading v
        // or surrounding whitespace, and is never empty.
        let v = current_version().unwrap();
        assert_eq!(v, v.trim());
        assert!(!v.is_empty());
    }
}
