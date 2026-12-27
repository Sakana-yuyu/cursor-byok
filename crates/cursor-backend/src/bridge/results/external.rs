//! Results of reading a diff, of driving the computer and of running a hook.

use cursor_proto::agent::v1 as agent;

use super::truncate;

const DIFF_BYTES: usize = 32 * 1024;
/// So that one huge file does not push out all the others.
const DIFF_FILE_BYTES: usize = 8 * 1024;
const DIFF_FILES: usize = 200;

fn trimmed(text: &Option<String>) -> &str {
    text.as_deref().unwrap_or_default().trim()
}

fn file_diff(file: &agent::FileDiff) -> String {
    let from = file.from.trim();
    let path = match file.to.trim() {
        "" => from,
        path => path,
    };
    let mut text = format!("{path} +{} -{}", file.added, file.removed);
    if !from.is_empty() && from != path {
        text.push_str(&format!(" (renamed from {from})"));
    }
    if file.is_generated == Some(true) {
        text.push_str(" (generated)");
    }
    let mut body = String::new();
    for (index, chunk) in file.chunks.iter().enumerate() {
        if index > 0 {
            body.push('\n');
        }
        match chunk.content.trim_end_matches('\n') {
            "" => body.push_str(&format!(
                "@@ -{},{} +{},{} @@\n",
                chunk.old_start, chunk.old_lines, chunk.new_start, chunk.new_lines
            )),
            content => {
                body.push_str(content);
                body.push('\n');
            }
        }
        for line in &chunk.lines {
            body.push_str(line);
            body.push('\n');
        }
    }
    let body = body.trim_end_matches('\n');
    if !body.is_empty() {
        text.push('\n');
        text.push_str(&truncate(
            &format!("GitDiff file {path}"),
            body,
            DIFF_FILE_BYTES,
        ));
    }
    text
}

fn submodules(submodules: &[agent::get_diff_response::SubmoduleDiff]) -> Option<String> {
    let mut entries: Vec<_> = submodules
        .iter()
        .map(|module| {
            let state = if module.errored {
                "errored".to_string()
            } else {
                format!(
                    "files={}",
                    module.diff.as_ref().map_or(0, |d| d.diffs.len())
                )
            };
            format!("{} ({state})", module.relative_path.trim())
        })
        .collect();
    entries.sort_unstable();
    (!entries.is_empty()).then(|| format!("submodules: {}", entries.join(", ")))
}

pub(super) fn diff(response: Option<&agent::GetDiffResponse>) -> String {
    let Some(response) = response else {
        return "git diff result missing".into();
    };
    let mut header = Vec::new();
    let sha = trimmed(&response.head_sha);
    if !sha.is_empty() {
        header.push(format!("head_sha={sha}"));
    }
    if let Some(dirty) = response.has_uncommitted_changes {
        header.push(format!("has_uncommitted_changes={dirty}"));
    }
    let patch = trimmed(&response.patch_id);
    if !patch.is_empty() {
        header.push(format!("patch_id={patch}"));
    }
    let files = response.diff.as_ref().map_or(&[][..], |d| &d.diffs);
    if files.is_empty() {
        return if header.is_empty() {
            "git diff empty".into()
        } else {
            format!("git diff empty ({})", header.join(" "))
        };
    }
    let added: i64 = files.iter().map(|f| i64::from(f.added)).sum();
    let removed: i64 = files.iter().map(|f| i64::from(f.removed)).sum();
    header.insert(
        0,
        format!("git diff files={} +{added} -{removed}", files.len()),
    );

    let listed = files.len().min(DIFF_FILES);
    let mut body = files[..listed]
        .iter()
        .map(file_diff)
        .collect::<Vec<_>>()
        .join("\n\n");
    if let Some(submodules) = submodules(&response.submodule_diffs) {
        body.push_str("\n\n");
        body.push_str(&submodules);
    }
    // Notes go first: cutting the whole answer takes its end.
    let mut notes = Vec::new();
    if files.len() > listed {
        notes.push(format!(
            "[truncated: listed {listed} of {} files]",
            files.len()
        ));
    }
    let cut = !notes.is_empty();
    notes.push("[hint: scope the query with target_paths, or use output_format=\"name_status_and_numstat\" for an overview]".into());
    let header = header.join(" ");
    let lead = format!("{header}\n{}\n\n", notes.join("\n"));
    let budget = DIFF_BYTES.saturating_sub(lead.len()).max(1024);
    let shown = truncate("GitDiff", &body, budget);
    if !cut && shown == body {
        format!("{header}\n\n{body}")
    } else {
        format!("{lead}{shown}")
    }
}

pub(super) fn computer(result: &agent::ComputerUseResult) -> String {
    use agent::computer_use_result::Result as In;

    let line = |text: &mut String, label: &str, value: &Option<String>| {
        let value = trimmed(value);
        if !value.is_empty() {
            text.push_str(&format!("\n{label}: {value}"));
        }
    };
    match &result.result {
        Some(In::Success(s)) => {
            let mut text = format!(
                "computer use completed: {} actions in {} ms",
                s.action_count, s.duration_ms
            );
            line(&mut text, "log", &s.log);
            line(&mut text, "screenshot", &s.screenshot_path);
            if !trimmed(&s.screenshot).is_empty() {
                text.push_str("\nscreenshot captured (inline)");
            }
            text
        }
        Some(In::Error(e)) => {
            let mut text = format!("computer use failed: {}", e.error.trim());
            line(&mut text, "log", &e.log);
            text
        }
        None => "computer use completed with no result".into(),
    }
}

/// What a hook's answer says to the model.
pub(super) fn hook(response: Option<&agent::ExecuteHookResponse>) -> String {
    use agent::execute_hook_response::Response;

    let labelled = |hook: &str, parts: &[(&str, &Option<String>)]| {
        let parts: Vec<_> = parts
            .iter()
            .filter(|(_, value)| !trimmed(value).is_empty())
            .map(|(label, value)| format!("{label}: {}", trimmed(value)))
            .collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!("{hook} hook: {}", parts.join("; "))
        }
    };
    match response.and_then(|r| r.response.as_ref()) {
        Some(Response::PreCompact(r)) => trimmed(&r.user_message).to_string(),
        Some(Response::PreToolUse(r)) => labelled(
            "pre-tool-use",
            &[
                ("permission", &r.permission),
                ("message", &r.user_message),
                ("agent message", &r.agent_message),
            ],
        ),
        Some(Response::SubagentStart(r)) => labelled(
            "subagent-start",
            &[("permission", &r.permission), ("message", &r.user_message)],
        ),
        Some(Response::SubagentStop(r)) => {
            format!("subagent-stop hook: {}", trimmed(&r.followup_message))
        }
        Some(Response::PostToolUse(r)) => {
            format!("post-tool-use hook: {}", trimmed(&r.additional_context))
        }
        Some(Response::PostToolUseFailure(_)) => "post-tool-use-failure hook".into(),
        _ => String::new(),
    }
}
