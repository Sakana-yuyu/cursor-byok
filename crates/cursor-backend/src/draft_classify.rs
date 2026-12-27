//! Scores how well the input box's draft matches the suggested projects,
//! chats and connectors (Go `grok_draft.go`). It runs on every edit, so it is
//! only string matching on this machine.

use std::collections::HashSet;
use std::sync::LazyLock;

use cursor_proto::aiserver::v1::{
    ClassifyDraftRequest, ClassifyDraftResponse, ComposerDraftCandidateScore,
};
use regex::Regex;

use crate::skill_store::go_lower;

/// How many candidates one request may carry.
pub const MAX_CANDIDATES: usize = 2048;

/// The model name the client is told.
pub const MODEL: &str = "local-lexical-v1";

static HAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Han}$").expect("han"));
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{L}\p{Nd}]$").expect("word"));

fn is_han(c: char) -> bool {
    HAN.is_match(c.encode_utf8(&mut [0; 4]))
}

fn is_word(c: char) -> bool {
    WORD.is_match(c.encode_utf8(&mut [0; 4]))
}

/// The terms of a text: whole words for letters and digits, and every pair of
/// neighbouring Han characters, so `git` does not match `GitHub`.
pub fn draft_terms(text: &str) -> HashSet<String> {
    let mut terms = HashSet::new();
    let text = go_lower(text);
    let mut start: Option<usize> = None;
    let mut prev: Option<char> = None;
    for (i, c) in text.char_indices() {
        let han = is_han(c);
        if !han && is_word(c) {
            start.get_or_insert(i);
            prev = None;
            continue;
        }
        if let Some(from) = start.take() {
            terms.insert(text[from..i].to_string());
        }
        if han {
            if let Some(before) = prev {
                terms.insert([before, c].iter().collect());
            }
            prev = Some(c);
        } else {
            prev = None;
        }
    }
    if let Some(from) = start {
        terms.insert(text[from..].to_string());
    }
    terms
}

/// The scores for a request, or the reason it is refused.
pub fn classify_draft(request: &ClassifyDraftRequest) -> Result<ClassifyDraftResponse, String> {
    if request.candidates.len() > MAX_CANDIDATES {
        return Err("草稿候选数量超出上限".into());
    }
    let draft = draft_terms(&request.draft);
    let mut response = ClassifyDraftResponse {
        model: MODEL.into(),
        ..Default::default()
    };
    for candidate in &request.candidates {
        let mut text = candidate.text.as_str();
        if candidate.kind == "connector" {
            text = text.split(" (").next().unwrap_or(text);
        }
        let label = draft_terms(text);
        let hits = label.iter().filter(|word| draft.contains(*word)).count();
        let probability = if label.is_empty() {
            0.0
        } else {
            hits as f64 / label.len() as f64
        };
        response.scores.push(ComposerDraftCandidateScore {
            kind: candidate.kind.clone(),
            id: candidate.id.clone(),
            probability,
        });
        // 0 to 1 tells a new chat from an existing project; 1 to 2 is how
        // strongly a chat is related.
        match candidate.kind.as_str() {
            "project" => response.scope = response.scope.max(probability),
            "chat" => response.scope = response.scope.max(2.0 * probability),
            _ => {}
        }
    }
    Ok(response)
}
