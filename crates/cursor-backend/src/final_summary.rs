//! The `send_final_summary` call: a short summary kept for the list of
//! conversations. It is not the reply the user reads, and the turn goes on
//! after it.

use crate::go_decode::{Kind, decode_struct};

/// What the call comes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The model is told why the summary was refused.
    Error(String),
    /// The summary, if there was one. The model is told the same text.
    Success { summary: Option<String> },
}

impl Outcome {
    /// What the model is told.
    pub fn payload(&self) -> &str {
        match self {
            Self::Error(message) => message,
            Self::Success { summary } => summary.as_deref().unwrap_or(""),
        }
    }
}

/// Read the arguments the way Go reads them into a struct.
pub fn prepare(args_json: &str) -> Outcome {
    if args_json.trim().is_empty() {
        return Outcome::Success { summary: None };
    }
    let decoded = decode_struct(
        args_json,
        "decode send_final_summary args failed: ",
        "sendFinalSummaryArgsJSON",
        &[("final_summary", Kind::Text)],
    );
    if let Some(message) = decoded.error {
        return Outcome::Error(message);
    }
    let summary = decoded.text("final_summary");
    let summary = summary.trim();
    Outcome::Success {
        summary: (!summary.is_empty()).then(|| summary.to_owned()),
    }
}
