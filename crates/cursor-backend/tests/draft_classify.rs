//! Replays recorded draft scoring and compares it with Go.

use cursor_backend::draft_classify::*;
use cursor_proto::aiserver::v1::{ClassifyDraftRequest, ComposerDraftCandidate};
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn candidate(kind: &str, text: &str) -> ComposerDraftCandidate {
    ComposerDraftCandidate {
        kind: kind.into(),
        id: String::new(),
        text: text.into(),
    }
}

#[test]
fn matches_go() {
    let text = include_str!("golden/draft_classify.jsonl");
    let mut rows = 0;
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if let Some(n) = row.get("big") {
            let n = n.as_u64().unwrap() as usize;
            let request = ClassifyDraftRequest {
                draft: "x".into(),
                candidates: (0..n).map(|_| candidate("chat", "x")).collect(),
            };
            match classify_draft(&request) {
                // Go words it with the status code in front: resource_exhausted.
                Err(e) => assert_eq!(format!("resource_exhausted: {e}"), s(&row["err"])),
                Ok(response) => {
                    assert_eq!(response.scope, row["scope"].as_f64().unwrap());
                    assert_eq!(response.scores.len() as u64, row["n"].as_u64().unwrap());
                }
            }
            continue;
        }
        let draft = s(&row["draft"]);
        let mut terms: Vec<String> = draft_terms(&draft).into_iter().collect();
        terms.sort();
        let want: Vec<String> = row["terms"]
            .as_array()
            .into_iter()
            .flatten()
            .map(s)
            .collect();
        assert_eq!(terms, want, "{line}");
        let request = ClassifyDraftRequest {
            draft,
            candidates: row["cands"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| ComposerDraftCandidate {
                    kind: s(&c[0]),
                    id: s(&c[1]),
                    text: s(&c[2]),
                })
                .collect(),
        };
        let response = classify_draft(&request).unwrap();
        assert_eq!(response.model, s(&row["model"]));
        assert_eq!(response.scope, row["scope"].as_f64().unwrap(), "{line}");
        let scores = row["scores"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        assert_eq!(response.scores.len(), scores.len(), "{line}");
        for (got, want) in response.scores.iter().zip(scores) {
            assert_eq!(got.kind, s(&want[0]));
            assert_eq!(got.id, s(&want[1]));
            assert_eq!(got.probability, want[2].as_f64().unwrap(), "{line}");
        }
    }
    assert_eq!(rows, 602);
}
