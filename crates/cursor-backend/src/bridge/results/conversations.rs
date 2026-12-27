//! `SearchConversations`: hits from the client's index of past conversations.
//!
//! An index that is still being built makes "no hits" mean little, so what the
//! client says about its index is passed on, ahead of the hits.

use crate::go_fmt::quoted;
use std::fmt::Write as _;

use cursor_proto::agent::v1 as agent;

use agent::conversation_search_result::Result as In;

use super::super::args::{self, Args};
use super::{Card, truncate};

const DEFAULT_LIMIT: i32 = 20;
const MAX_LIMIT: i32 = 50;
const BYTES: usize = 16 * 1024;
const SNIPPET: usize = 1024;
const HITS: usize = 50;

/// A time in milliseconds as RFC 3339, in UTC and to the second.
fn timestamp(milliseconds: i64) -> String {
    let seconds = milliseconds.div_euclid(1000);
    let (days, time) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date, counting years from 1 March.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

fn hit(hit: &agent::ConversationSearchHit) -> String {
    use agent::ConversationSearchSource as Source;

    let source = match Source::try_from(hit.source) {
        Ok(Source::Local) => "local",
        Ok(Source::CloudCache) => "cloud_cache",
        _ => "unknown",
    };
    let mut attributes = format!("source={source}");
    if hit.updated_at_ms > 0 {
        let _ = write!(attributes, ", updated={}", timestamp(hit.updated_at_ms));
    }
    let title = match hit.title.trim() {
        "" => "(untitled)",
        title => title,
    };
    let mut text = format!("{}  {title} ({attributes})", hit.conversation_id.trim());
    let snippet = hit.snippet.as_deref().unwrap_or_default().trim();
    if !snippet.is_empty() {
        text.push_str("\n  ");
        text.push_str(&truncate("SearchConversations snippet", snippet, SNIPPET));
    }
    text
}

fn found(success: &agent::ConversationSearchSuccess, query: &str) -> String {
    let hits = &success.hits;
    let header = format!(
        "conversation search: {} matches for {}",
        hits.len(),
        quoted(query)
    );
    let mut notes = Vec::new();
    if success.rebuilding {
        notes.push("[index rebuilding: the client is still rebuilding its conversation index, so this result set is incomplete. A conversation missing here is not evidence that it does not exist - retry the search later before drawing any conclusion from a miss.]".to_string());
    }
    if success.partial {
        notes.push("[index partial: only part of the conversation history has been indexed so far. A conversation missing here is not evidence that it does not exist.]".to_string());
    }
    if success.truncated {
        notes.push("[truncated: the client capped this result set; more matches exist. Raise limit or use a narrower query to reach the rest.]".to_string());
    }
    let listed = hits.len().min(HITS);
    if hits.len() > listed {
        notes.push(format!(
            "[truncated: listed {listed} of {} hits]",
            hits.len()
        ));
    }
    if hits.is_empty() {
        return if notes.is_empty() {
            format!(
                "{header}\nThe conversation index reported a healthy state, so this query really has no matches."
            )
        } else {
            format!("{header}\n{}", notes.join("\n"))
        };
    }
    let body = hits[..listed]
        .iter()
        .map(hit)
        .collect::<Vec<_>>()
        .join("\n");
    let mut lead = format!("{header}\n");
    if !notes.is_empty() {
        lead.push_str(&notes.join("\n"));
        lead.push('\n');
    }
    lead.push('\n');
    let budget = BYTES.saturating_sub(lead.len()).max(1024);
    format!("{lead}{}", truncate("SearchConversations", &body, budget))
}

pub(super) fn apply(
    args: &Args,
    tool_call_id: &str,
    result: Option<&agent::ConversationSearchResult>,
) -> (String, Card) {
    // One unusable argument discards them all.
    let (query, limit) = match args::int32(args, &["limit", "max_results", "maxResults"]) {
        Ok(limit) => (
            args::string(args, &["query", "q"]).trim().to_string(),
            limit
                .filter(|&limit| limit > 0)
                .map_or(DEFAULT_LIMIT, |limit| limit.min(MAX_LIMIT)),
        ),
        Err(_) => (String::new(), DEFAULT_LIMIT),
    };
    let payload = match result {
        None => "conversation search result missing".into(),
        Some(agent::ConversationSearchResult {
            result: Some(In::Error(e)),
        }) => format!("conversation search failed: {}", e.error.trim()),
        Some(agent::ConversationSearchResult {
            result: Some(In::Success(success)),
        }) => found(success, &query),
        Some(_) => found(&Default::default(), &query),
    };
    let call = agent::SearchConversationsToolCall {
        args: Some(agent::ConversationSearchArgs {
            query,
            tool_call_id: tool_call_id.into(),
            limit: Some(limit),
        }),
        result: result.cloned(),
    };
    (payload, Card::SearchConversationsToolCall(call))
}
