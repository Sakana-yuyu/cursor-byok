//! Image parts, from memory or from a file on disk.

use std::path::Path;

use super::types::ImageContent;

fn sniff(data: &[u8]) -> Option<&'static str> {
    match data {
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            b'V',
            b'P',
            ..,
        ] => Some("image/webp"),
        [b'B', b'M', ..] => Some("image/bmp"),
        [0, 0, 1 | 2, 0, ..] => Some("image/x-icon"),
        _ => None,
    }
}

/// The declared type, else what the bytes say, else what the name says.
pub fn mime_type(declared: &str, path: &str, data: &[u8]) -> String {
    let declared = declared.trim().to_lowercase();
    if !declared.is_empty() {
        return declared;
    }
    if let Some(found) = sniff(data) {
        return found.into();
    }
    let extension = Path::new(path.trim())
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_lowercase();
    match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/png",
    }
    .into()
}

/// The bytes and media type of an image part.
pub fn resolve(image: Option<&ImageContent>) -> Result<(Vec<u8>, String), String> {
    let image = image.ok_or("image content is required")?;
    let path = image.path.trim();
    let data = if !image.data.is_empty() {
        image.data.clone()
    } else if path.is_empty() {
        return Err("image content is missing data and path".into());
    } else {
        std::fs::read(path).map_err(|e| format!("read image content failed: {e}"))?
    };
    let media_type = mime_type(&image.mime_type, &image.path, &data);
    Ok((data, media_type))
}
