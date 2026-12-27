//! Guarded image downloader and vision-model proxy runner (Go `vision_proxy.go` + `vision_url_guard.go`).

use std::net::ToSocketAddrs as _;
use std::time::Duration;

use crate::model::types::{ContentPart, ImageContent, Message as ModelMessage, StreamRequest};
use crate::provider_launcher::RouterProviderLauncher;
use crate::vision_url_guard;

pub const DEFAULT_VISION_IMAGE_MAX_BYTES: usize = 10 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

/// Downloads a remote image while enforcing `vision_url_guard` on the initial URL
/// and every redirect hop, plus a hard byte cap.
pub async fn download_guarded_image(
    http: &reqwest::Client,
    raw_url: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, String), String> {
    let limit = if max_bytes == 0 {
        DEFAULT_VISION_IMAGE_MAX_BYTES
    } else {
        max_bytes
    };
    let mut current_url = raw_url.trim().to_string();
    for _ in 0..=MAX_REDIRECTS {
        let lookup = |host: &str| {
            let addrs: Vec<Option<std::net::IpAddr>> = format!("{host}:80")
                .to_socket_addrs()
                .map_err(|e| e.to_string())?
                .map(|sa| Some(sa.ip()))
                .collect();
            Ok(addrs)
        };
        vision_url_guard::validate_raw_url(&current_url, &lookup, false)?;

        let resp = http
            .get(&current_url)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| format!("download vision image failed: {e}"))?;

        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "redirect response missing Location header".to_string())?;
            let resolved = url::Url::parse(&current_url)
                .and_then(|base| base.join(loc))
                .map_err(|e| format!("invalid redirect URL: {e}"))?;
            current_url = resolved.to_string();
            continue;
        }
        if !resp.status().is_success() {
            return Err(format!("image fetch returned HTTP {}", resp.status()));
        }
        let mime = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/png")
            .split(';')
            .next()
            .unwrap_or("image/png")
            .trim()
            .to_string();
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        if bytes.len() > limit {
            return Err(format!("image size {} exceeds limit {limit}", bytes.len()));
        }
        return Ok((bytes.to_vec(), mime));
    }
    Err("too many redirects while fetching image".into())
}

/// Calls a configured vision model to describe an image.
pub async fn describe_image(
    launcher: &RouterProviderLauncher,
    vision_model_id: &str,
    image_bytes: Vec<u8>,
    mime_type: String,
    instruction: String,
) -> Result<String, String> {
    let req = StreamRequest {
        model_call_id: "vision-describe".into(),
        model_id: vision_model_id.to_string(),
        max_tokens: 1024,
        messages: vec![ModelMessage {
            role: "user".into(),
            content_parts: vec![
                ContentPart {
                    part_type: "text".into(),
                    text: instruction,
                    image: None,
                },
                ContentPart {
                    part_type: "image".into(),
                    text: String::new(),
                    image: Some(ImageContent {
                        mime_type,
                        path: String::new(),
                        data: image_bytes,
                    }),
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    launcher.stream_oneshot(&req).await
}
