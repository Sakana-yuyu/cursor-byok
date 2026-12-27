//! The image-reading side of a turn: the `see_image` call, and the record
//! kept of a delegation to the model that reads images, which the home
//! screen shows as a task.

use std::collections::HashMap;

use crate::go_decode::{Kind, decode_struct};

/// What a `see_image` call asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeeImageArgs {
    pub image_path: String,
    pub mode: String,
    pub question: String,
}

/// Read the arguments of a `see_image` call.
pub fn decode_see_image_args(raw: &str) -> Result<SeeImageArgs, String> {
    const REQUIRED: &str = "image_path is required";
    if raw.is_empty() {
        return Err(REQUIRED.into());
    }
    let decoded = decode_struct(
        raw,
        "decode see_image args failed: ",
        "seeImageToolArgs",
        &[
            ("image_path", Kind::Text),
            ("mode", Kind::Text),
            ("question", Kind::Text),
        ],
    );
    if let Some(message) = decoded.error {
        return Err(message);
    }
    let args = SeeImageArgs {
        image_path: decoded.text("image_path").trim().to_owned(),
        mode: decoded.text("mode").trim().to_owned(),
        question: decoded.text("question").trim().to_owned(),
    };
    if args.image_path.is_empty() {
        return Err(REQUIRED.into());
    }
    Ok(args)
}

/// Whether the path names an image to be fetched rather than read from disk.
pub fn is_remote_image(image_path: &str) -> bool {
    image_path.starts_with("http://") || image_path.starts_with("https://")
}

/// How an image is read: `describe`, `ocr`, or else left to the model.
pub fn normalize_mode(value: &str) -> String {
    let mode = value.trim().to_lowercase();
    match mode.as_str() {
        "describe" | "ocr" => mode,
        _ => "auto".into(),
    }
}

/// What the user asked for next to the image, on one line and cut short, to
/// tell the reading model what the picture is wanted for.
pub fn truncate_user_context(text: &str) -> String {
    const MAX_CHARS: usize = 500;
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(MAX_CHARS).collect()
}

/// A failure cut to what fits on the task bar. Go cuts bytes, so a letter
/// may be cut through; each byte of it then shows as a replacement
/// character.
pub fn truncate_error(message: &str) -> String {
    const LIMIT: usize = 200;
    if message.len() <= LIMIT {
        return message.to_owned();
    }
    let kept = &message.as_bytes()[..LIMIT];
    let valid = match std::str::from_utf8(kept) {
        Ok(text) => text.len(),
        Err(error) => error.valid_up_to(),
    };
    let mut out = String::from_utf8_lossy(&kept[..valid]).into_owned();
    out.extend(std::iter::repeat_n('\u{fffd}', LIMIT - valid));
    out.push_str("...");
    out
}

/// The key a request's delegation is kept under.
pub fn run_key(request_id: &str) -> String {
    format!("vision:{}", request_id.trim())
}

/// How far the delegation has got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub id: String,
    pub parent_request_id: String,
    /// What the user wanted of the image; the title of the task.
    pub intent: String,
    pub description: String,
    pub model_id: String,
    pub model_name: String,
    pub mode: String,
    pub status: String,
    pub total: i64,
    pub completed: i64,
    pub failed: i64,
    pub progress_summary: String,
    pub error: String,
    pub finished: bool,
}

impl Run {
    /// The title shown: what the user wanted, or a fixed one.
    pub fn title(&self) -> String {
        let intent = self.intent.as_str();
        if intent.is_empty() {
            self.description.clone()
        } else {
            format!("视觉委派：{intent}")
        }
    }
}

/// The title when there is no delegation to show.
pub const DEFAULT_TITLE: &str = "视觉委派识图";

/// The delegations of the requests being served.
#[derive(Debug, Default)]
pub struct Runs(HashMap<String, Run>);

impl Runs {
    /// Start a delegation, or, for a request that already has one (several
    /// images in a turn), take the new total of images.
    pub fn begin(
        &mut self,
        request_id: &str,
        model_id: &str,
        model_name: &str,
        mode: &str,
        total: i64,
        intent: &str,
    ) {
        if total <= 0 {
            return;
        }
        let key = run_key(request_id);
        let run = self.0.entry(key.clone()).or_insert_with(|| Run {
            id: key,
            parent_request_id: request_id.trim().to_owned(),
            intent: intent.trim().to_owned(),
            description: DEFAULT_TITLE.into(),
            model_id: model_id.to_owned(),
            model_name: model_name.to_owned(),
            mode: mode.to_owned(),
            status: "running".into(),
            total: 0,
            completed: 0,
            failed: 0,
            progress_summary: String::new(),
            error: String::new(),
            finished: false,
        });
        run.total = total;
        run.status = "running".into();
    }

    /// One image has been read, or has failed with this error.
    pub fn image_done(&mut self, request_id: &str, error: Option<&str>) {
        let Some(run) = self.0.get_mut(&run_key(request_id)) else {
            return;
        };
        match error {
            Some(error) => {
                run.failed += 1;
                if run.error.is_empty() {
                    run.error = truncate_error(error);
                }
            }
            None => run.completed += 1,
        }
        let done = run.completed + run.failed;
        run.progress_summary = if run.total - done == 0 {
            format!("识图完成 {}/{}", run.completed, run.total)
        } else if run.failed > 0 {
            format!(
                "识图成功 {}，失败 {}（共 {}）",
                run.completed, run.failed, run.total
            )
        } else {
            format!("识图中 {done}/{}", run.total)
        };
    }

    /// The delegation is over, with this final status.
    pub fn finish(&mut self, request_id: &str, status: &str) {
        let Some(run) = self.0.get_mut(&run_key(request_id)) else {
            return;
        };
        run.status = status.to_owned();
        run.finished = true;
        match status {
            "completed" => {
                run.progress_summary = format!("识图完成 {}/{}", run.completed, run.total);
            }
            "failed" => {
                if run.error.is_empty() {
                    run.error = format!("{} 张图片识图失败", run.failed);
                }
                run.progress_summary =
                    format!("识图失败 {}/{}", run.completed + run.failed, run.total);
            }
            _ => {}
        }
    }

    pub fn get(&self, request_id: &str) -> Option<&Run> {
        self.0.get(&run_key(request_id))
    }
}
