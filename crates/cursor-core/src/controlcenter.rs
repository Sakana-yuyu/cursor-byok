//! The Rust port of `internal/controlcenter/`.
//!
//! Replace each `unimplemented!` with the port of the source function. Return `Err` where
//! the source throws or raises: the caller gets an error there too. After changing a
//! signature, run `rust-anything refresh` to regenerate the bindings. `rust-anything diff` checks
//! behavior against what the source recorded.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// Port of `NewError` (`internal/controlcenter/support.go:44`).
///
/// The Go version returns a `*CodedError` as `error`. Across the FFI boundary
/// an `Err(String)` carries the same user-facing message; the code is not
/// recoverable by callers anyway (`ErrorCode` stays in Go).
pub fn new_error(code: String, message: String) -> Result<(), String> {
    let _ = code;
    Err(message)
}

/// Port of `ClampLimit` (`internal/controlcenter/support.go:52`).
pub fn clamp_limit(limit: i64, fallback: i64, min: i64, max: i64) -> Result<i64, String> {
    let mut limit = limit;
    if limit == 0 {
        limit = fallback;
    }
    if limit < min {
        return Ok(min);
    }
    if limit > max {
        return Ok(max);
    }
    Ok(limit)
}

/// Port of `EncodeOffsetCursor` (`internal/controlcenter/support.go:65`).
pub fn encode_offset_cursor(offset: i64) -> Result<String, String> {
    if offset <= 0 {
        return Ok(String::new());
    }
    Ok(URL_SAFE_NO_PAD.encode(offset.to_string().as_bytes()))
}

/// Port of `DecodeOffsetCursor` (`internal/controlcenter/support.go:72`).
pub fn decode_offset_cursor(cursor: String) -> Result<i64, String> {
    let cursor = cursor.trim();
    if cursor.is_empty() {
        return Ok(0);
    }
    let raw = URL_SAFE_NO_PAD
        .decode(cursor.as_bytes())
        .map_err(|_| "cursor is invalid".to_string())?;
    let text = String::from_utf8(raw).map_err(|_| "cursor is invalid".to_string())?;
    // Go strconv.Atoi: leading +/- allowed, no spaces, decimal only.
    let offset: i64 = text.parse().map_err(|_| "cursor is invalid".to_string())?;
    if offset < 0 {
        return Err("cursor is invalid".to_string());
    }
    Ok(offset)
}
