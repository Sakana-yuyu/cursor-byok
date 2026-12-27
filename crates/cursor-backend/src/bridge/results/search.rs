//! Results of looking for things: `Glob`, `Grep` and `Ls`.
//!
//! A search over several workspaces is walked in path order, which decides what
//! is kept when the answer is too long to replay.

use cursor_proto::agent::v1 as agent;

use agent::grep_result::Result as Grep;
use agent::grep_union_result::Result as Union;

use super::super::args::{self, Args};
use super::{Card, truncate};

const GLOB_FILES: usize = 200;
const CONTENT_BYTES: usize = 32 * 1024;
const MATCH_BYTES: usize = 2 * 1024;
const MATCHES_PER_FILE: usize = 100;
const MATCHES: usize = 300;
const LIST: usize = 300;

fn count(length: usize) -> i32 {
    i32::try_from(length).unwrap_or(i32::MAX)
}

/// The first list of files, workspaces before the active editor.
fn first_files(success: &mut agent::GrepSuccess) -> Option<&mut agent::GrepFilesResult> {
    let mut workspaces: Vec<_> = success.workspace_results.iter_mut().collect();
    workspaces.sort_by(|a, b| a.0.cmp(b.0));
    workspaces
        .into_iter()
        .map(|(_, union)| union)
        .chain(success.active_editor_result.as_mut())
        .find_map(|union| match &mut union.result {
            Some(Union::Files(files)) => Some(files),
            _ => None,
        })
}

pub(super) fn glob(args: &Args, result: Option<&agent::GrepResult>) -> (String, Card) {
    use agent::glob_tool_result::Result as Out;

    let text = |keys: &[&str]| args::string(args, keys).trim().to_string();
    let pattern = text(&["glob_pattern", "globPattern", "pattern"]);
    let directory = text(&["target_directory", "targetDirectory", "path"]);

    let mut result = result.cloned();
    let mut found = None;
    if let Some(Grep::Success(success)) = result.as_mut().and_then(|r| r.result.as_mut())
        && let Some(files) = first_files(success)
    {
        if files.total_files <= 0 {
            files.total_files = count(files.files.len());
        }
        if files.files.len() > GLOB_FILES {
            files.files.truncate(GLOB_FILES);
            files.client_truncated = true;
        }
        found = Some(files.clone());
    }

    let payload = match &found {
        Some(files) if !files.files.is_empty() => {
            let mut text = files.files.join("\n");
            let more = i64::from(files.total_files) - files.files.len() as i64;
            if more > 0 {
                text.push_str(&format!("\n...there are still {more} files..."));
            }
            text
        }
        _ => match (pattern.as_str(), directory.as_str()) {
            ("", "") => "no matches".into(),
            (pattern, "") => format!("no matches for {pattern}"),
            ("", directory) => format!("no matches in {directory}"),
            (pattern, directory) => format!("no matches for {pattern} in {directory}"),
        },
    };

    let failed = |error: &str| {
        Out::Error(agent::GlobToolError {
            error: error.into(),
        })
    };
    let converted = match result.as_ref().map(|r| r.result.as_ref()) {
        None => failed("glob result missing"),
        Some(Some(Grep::Success(_))) => match found {
            None => failed("glob files result missing"),
            Some(files) => Out::Success(agent::GlobToolSuccess {
                pattern: pattern.clone(),
                path: directory.clone(),
                files: files.files,
                total_files: files.total_files,
                client_truncated: files.client_truncated,
                ripgrep_truncated: files.ripgrep_truncated,
            }),
        },
        Some(Some(Grep::Error(e))) => failed(&e.error),
        Some(None) => failed("unknown glob result"),
    };
    let call = agent::GlobToolCall {
        args: Some(agent::GlobToolArgs {
            target_directory: (!directory.is_empty()).then_some(directory),
            glob_pattern: pattern,
        }),
        result: Some(agent::GlobToolResult {
            result: Some(converted),
        }),
    };
    (payload, Card::GlobToolCall(call))
}

/// What is left of the replay allowance, shared by all workspaces.
struct Budget {
    bytes: usize,
    matches: usize,
}

impl Budget {
    fn spent(&self) -> bool {
        self.bytes == 0 || self.matches == 0
    }
}

fn shorten(union: &mut agent::GrepUnionResult, budget: &mut Budget) {
    match &mut union.result {
        Some(Union::Content(content)) => shorten_content(content, budget),
        Some(Union::Files(list)) => {
            if list.total_files <= 0 {
                list.total_files = count(list.files.len());
            }
            if list.files.len() > LIST {
                list.files.truncate(LIST);
                list.client_truncated = true;
            }
        }
        Some(Union::Count(list)) => {
            if list.total_files <= 0 {
                list.total_files = count(list.counts.len());
            }
            if list.counts.len() > LIST {
                list.counts.truncate(LIST);
                list.client_truncated = true;
            }
        }
        None => {}
    }
}

fn bytes(files: &[agent::GrepFileMatch]) -> usize {
    files
        .iter()
        .flat_map(|file| &file.matches)
        .map(|found| found.content.len())
        .sum()
}

fn shorten_content(content: &mut agent::GrepContentResult, budget: &mut Budget) {
    let original = bytes(&content.matches);
    let total = content.matches.len();
    let mut truncated = false;
    let mut kept = Vec::new();
    for file in std::mem::take(&mut content.matches) {
        if budget.spent() {
            truncated = true;
            break;
        }
        let available = file.matches.len();
        let mut matches = Vec::new();
        for mut found in file.matches {
            if matches.len() >= MATCHES_PER_FILE || budget.spent() {
                break;
            }
            let shown = truncate("Grep match", &found.content, MATCH_BYTES);
            if shown != found.content {
                found.content = shown;
                found.content_truncated = true;
                truncated = true;
            }
            if found.content.len() > budget.bytes {
                found.content = truncate("Grep", &found.content, budget.bytes);
                found.content_truncated = true;
                truncated = true;
            }
            // A blank line ends the file here.
            if found.content.trim().is_empty() {
                break;
            }
            budget.bytes -= found.content.len();
            budget.matches -= 1;
            matches.push(found);
        }
        truncated |= matches.len() < available;
        if !matches.is_empty() {
            kept.push(agent::GrepFileMatch {
                file: file.file,
                matches,
            });
        }
    }
    if truncated || kept.len() < total {
        content.client_truncated = true;
        let note = agent::GrepContentMatch {
            line_number: 0,
            content: format!(
                "[truncated: Grep result exceeded {CONTENT_BYTES} bytes; showing {} of {original} bytes]",
                bytes(&kept)
            ),
            content_truncated: true,
            is_context_line: true,
        };
        match kept.last_mut() {
            Some(file) => file.matches.push(note),
            None => kept.push(agent::GrepFileMatch {
                file: "[truncated]".into(),
                matches: vec![note],
            }),
        }
    }
    content.matches = kept;
}

pub(super) fn grep(
    args: &Args,
    tool_call_id: &str,
    result: Option<&agent::GrepResult>,
) -> (String, Card) {
    let mut result = result.cloned();
    if let Some(Grep::Success(success)) = result.as_mut().and_then(|r| r.result.as_mut()) {
        let mut budget = Budget {
            bytes: CONTENT_BYTES,
            matches: MATCHES,
        };
        let mut workspaces: Vec<_> = success.workspace_results.iter_mut().collect();
        workspaces.sort_by(|a, b| a.0.cmp(b.0));
        for (_, union) in workspaces {
            shorten(union, &mut budget);
        }
        if let Some(union) = &mut success.active_editor_result {
            shorten(union, &mut budget);
        }
    }
    let payload = match result.as_ref().map(|r| r.result.as_ref()) {
        None => "grep result missing".into(),
        Some(Some(Grep::Success(s))) => {
            format!("grep success pattern={} mode={}", s.pattern, s.output_mode)
        }
        Some(Some(Grep::Error(e))) => e.error.clone(),
        Some(None) => "unknown grep result".into(),
    };
    let call = agent::GrepToolCall {
        args: Some(super::super::grep(args, tool_call_id).0),
        result,
    };
    (payload, Card::GrepToolCall(call))
}

pub(super) fn ls(
    args: &Args,
    tool_call_id: &str,
    result: Option<&agent::LsResult>,
) -> (String, Card) {
    use agent::ls_result::Result as Ls;

    let root = |node: &Option<agent::LsDirectoryTreeNode>| {
        node.as_ref()
            .map_or((String::new(), 0), |n| (n.abs_path.clone(), n.num_files))
    };
    let payload = match result.map(|r| r.result.as_ref()) {
        None => "ls result missing".into(),
        Some(Some(Ls::Success(s))) => {
            let (path, files) = root(&s.directory_tree_root);
            format!("ls success path={path} files={files}")
        }
        Some(Some(Ls::Error(e))) => e.error.clone(),
        Some(Some(Ls::Rejected(e))) => e.reason.clone(),
        Some(Some(Ls::Timeout(t))) => {
            format!("ls timeout path={}", root(&t.directory_tree_root).0)
        }
        Some(None) => "unknown ls result".into(),
    };
    // A wrongly typed field or item shows as empty; the rest is kept.
    let ignore = super::super::field(args, "ignore")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .map(|item| item.as_str().unwrap_or_default().to_string())
        .collect();
    let path = super::super::field(args, "path")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let call = agent::LsToolCall {
        args: Some(agent::LsArgs {
            path: path.trim().into(),
            ignore,
            tool_call_id: tool_call_id.into(),
            ..Default::default()
        }),
        result: result.cloned(),
    };
    (payload, Card::LsToolCall(call))
}
