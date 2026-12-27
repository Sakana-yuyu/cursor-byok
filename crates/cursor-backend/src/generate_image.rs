//! What a GenerateImage call is: the arguments it is recorded with, and
//! whether the image it carries is one that can be kept.
//!
//! The model hands the image over as base64 in the call itself. The call is
//! answered at once, here, and the turn ends with it.

use serde_json::Value;

use crate::go_decode::{Kind, decode_struct};
use crate::model::go_json;
use crate::shell_circuit::lower;

/// What the call comes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The model is told why the image was refused.
    Error(String),
    /// The image is kept. `payload` is what the model is told.
    Success {
        file_path: String,
        image_data: String,
        payload: String,
    },
}

/// The call, ready to be recorded and answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    /// The arguments as kept in the history: trimmed, and only what is set.
    pub history_args: String,
    pub outcome: Outcome,
}

#[derive(Default)]
struct Carrier {
    description: String,
    file_path: String,
    reference_image_paths: Vec<String>,
    image_data: String,
}

/// What a call is answered with when it fails: the message, or a stock one.
pub fn error_payload(message: &str) -> String {
    let text = message.trim();
    if text.is_empty() {
        "image generation failed".into()
    } else {
        text.to_owned()
    }
}

/// Prepare a call from its arguments as the model wrote them.
pub fn prepare(args_json: &str) -> Prepared {
    let (carrier, decode_error) = decode(args_json);
    let history_args = history_args(&carrier);
    let outcome = match decode_error {
        Some(message) => Outcome::Error(message),
        None => match normalize_base64(&carrier.image_data) {
            Err(message) => Outcome::Error(error_payload(&message)),
            Ok(image_data) => {
                let file_path = carrier.file_path.trim().to_owned();
                let payload = if file_path.is_empty() {
                    format!(
                        "generate image success image_data_bytes={}",
                        image_data.len()
                    )
                } else {
                    format!(
                        "generate image success file_path={file_path} image_data_bytes={}",
                        image_data.len()
                    )
                };
                Outcome::Success {
                    file_path,
                    image_data,
                    payload,
                }
            }
        },
    };
    Prepared {
        history_args,
        outcome,
    }
}

fn history_args(carrier: &Carrier) -> String {
    let mut payload = serde_json::Map::new();
    if !carrier.description.trim().is_empty() {
        payload.insert("description".into(), carrier.description.trim().into());
    }
    if !carrier.file_path.trim().is_empty() {
        payload.insert("file_path".into(), carrier.file_path.trim().into());
    }
    let paths: Vec<Value> = carrier
        .reference_image_paths
        .iter()
        .map(|path| path.trim())
        .filter(|path| !path.is_empty())
        .map(Value::from)
        .collect();
    if !paths.is_empty() {
        payload.insert("reference_image_paths".into(), Value::Array(paths));
    }
    go_json::encode(&Value::Object(payload))
}

/// The arguments as Go reads them into a struct.
fn decode(raw: &str) -> (Carrier, Option<String>) {
    if raw.is_empty() {
        return (Carrier::default(), None);
    }
    let decoded = decode_struct(
        raw,
        "decode GenerateImage args failed: ",
        "generateImageToolCarrier",
        &[
            ("description", Kind::Text),
            ("file_path", Kind::Text),
            ("image_data", Kind::Text),
            ("reference_image_paths", Kind::TextList),
        ],
    );
    let carrier = Carrier {
        description: decoded.text("description"),
        file_path: decoded.text("file_path"),
        reference_image_paths: decoded.list("reference_image_paths"),
        image_data: decoded.text("image_data"),
    };
    (carrier, decoded.error)
}

/// The image data with its blanks taken out, if it is base64 as it should be.
fn normalize_base64(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("GenerateImage image_data is required".into());
    }
    if lower(trimmed).starts_with("data:image/") {
        return Err("GenerateImage image_data must be raw base64 without a data URL prefix".into());
    }
    let compact: String = trimmed.split_whitespace().collect();
    match corrupt_at(compact.as_bytes()) {
        None => Ok(compact),
        Some(at) => Err(format!(
            "GenerateImage image_data must be valid base64: illegal base64 data at input byte {at}"
        )),
    }
}

/// Where Go's standard base64 decoder gives up, if it does. Padding is
/// required, and nothing may follow it.
fn corrupt_at(src: &[u8]) -> Option<usize> {
    let is_digit = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/';
    let mut at = 0;
    while at < src.len() {
        let mut j = 0;
        while j < 4 {
            if at == src.len() {
                // a quantum cut short
                return Some(at - j);
            }
            let byte = src[at];
            at += 1;
            if is_digit(byte) {
                j += 1;
                continue;
            }
            if byte != b'=' {
                return Some(at - 1);
            }
            match j {
                0 | 1 => return Some(at - 1),
                2 => {
                    if at == src.len() {
                        return Some(src.len());
                    }
                    if src[at] != b'=' {
                        return Some(at - 1);
                    }
                    at += 1;
                }
                _ => {}
            }
            // nothing may come after the padding
            return (at < src.len()).then_some(at);
        }
    }
    None
}
