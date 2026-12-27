//! Tools the client carries out beyond the workspace's files and terminals:
//! reading a diff from its source control, and driving the computer.

use cursor_proto::agent::v1 as agent;
use serde_json::Value;

use super::args::{self, Args};
use super::field;

/// How large an answer the client may send. Deliberately roomy: past it the
/// client answers nothing at all, so the cutting is done on our side instead.
const DIFF_RESPONSE_BYTES: i32 = 30 * 1024 * 1024;
/// Without untracked files a new file would look like no change at all.
const UNTRACKED_FILES: i32 = 100;

/// The request for a `GitDiff` call, in the workspace unless told otherwise.
pub(super) fn diff(args: &Args, workspace: &str) -> Result<agent::GetDiffRequest, String> {
    use agent::get_diff_request::OutputFormat as Format;

    let text = |keys: &[&str]| args::string(args, keys).trim().to_string();
    let flag = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| args.get(*key).and_then(Value::as_bool))
            .unwrap_or_default()
    };
    let unified_context_lines =
        args::int32(args, &["unified_context_lines", "unifiedContextLines"])?;
    let format = match text(&["output_format", "outputFormat"])
        .to_lowercase()
        .as_str()
    {
        "name_status" => Format::NameStatus,
        "name_status_and_numstat" => Format::NameStatusAndNumstat,
        "diffs_with_before_and_after" => Format::DiffsWithBeforeAndAfter,
        _ => Format::FileDiffs,
    };
    let cwd = match text(&["working_directory", "workingDirectory", "cwd"]) {
        cwd if cwd.is_empty() => workspace.trim().to_string(),
        cwd => cwd,
    };
    Ok(agent::GetDiffRequest {
        cwd,
        r#ref: text(&["ref"]),
        base_ref: text(&["base_ref", "baseRef"]),
        merge_base: flag(&["merge_base", "mergeBase"]),
        committed_only: flag(&["committed_only", "committedOnly"]),
        target_paths: args::strings(args, &["target_paths", "targetPaths"]),
        unified_context_lines,
        output_format: Some(format.into()),
        max_response_bytes: Some(DIFF_RESPONSE_BYTES),
        max_untracked_files: UNTRACKED_FILES,
        // The client drops whitespace changes by default; re-indenting is a change.
        include_space_changes: true,
        // Also what tells whether the tree is dirty when the diff is empty.
        return_head_sha: Some(true),
        ..Default::default()
    })
}

/// A field that must be a string if it is there.
pub(super) fn text(object: &Args, name: &str) -> Result<String, String> {
    match field(object, name) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("{name} must be a string")),
    }
}

/// A field that must be a whole 32-bit number if it is there.
pub(super) fn number(object: &Args, name: &str) -> Result<Option<i32>, String> {
    match field(object, name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("{name} must be an integer")),
    }
}

/// An object, where `null` stands for an empty one.
pub(super) fn object(value: &Value) -> Result<Args, String> {
    match value {
        Value::Null => Ok(Args::new()),
        Value::Object(object) => Ok(object.clone()),
        _ => Err("expected an object".into()),
    }
}

pub(super) fn list<'a>(object: &'a Args, name: &str) -> Result<&'a [Value], String> {
    match field(object, name) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(format!("{name} must be an array")),
    }
}

fn action(input: &Args) -> Result<agent::ComputerUseAction, String> {
    use agent::computer_use_action::Action;
    use agent::{MouseButton, ScrollDirection};

    let x = number(input, "x")?;
    let y = number(input, "y")?;
    let duration = number(input, "duration_ms")?;
    let amount = number(input, "amount")?.unwrap_or_default();
    let count = number(input, "count")?.unwrap_or_default();
    let typed = text(input, "text")?;
    let key = text(input, "key")?;
    let modifiers = text(input, "modifier_keys")?.trim().to_string();
    let modifier_keys = (!modifiers.is_empty()).then_some(modifiers);
    let button = i32::from(
        match text(input, "button")?.trim().to_lowercase().as_str() {
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            "back" => MouseButton::Back,
            "forward" => MouseButton::Forward,
            _ => MouseButton::Left,
        },
    );
    let direction = i32::from(
        match text(input, "direction")?.trim().to_lowercase().as_str() {
            "up" => ScrollDirection::Up,
            "left" => ScrollDirection::Left,
            "right" => ScrollDirection::Right,
            _ => ScrollDirection::Down,
        },
    );
    let mut path = Vec::new();
    for point in list(input, "path")? {
        let point = object(point)?;
        path.push(agent::Coordinate {
            x: number(&point, "x")?.unwrap_or_default(),
            y: number(&point, "y")?.unwrap_or_default(),
        });
    }
    let coordinate = (x.is_some() || y.is_some()).then(|| agent::Coordinate {
        x: x.unwrap_or_default(),
        y: y.unwrap_or_default(),
    });
    let kind = text(input, "type")?.trim().to_string();
    let action = match kind.to_lowercase().as_str() {
        "mouse_move" | "move" => Action::MouseMove(agent::MouseMoveAction { coordinate }),
        "click" => Action::Click(agent::ClickAction {
            coordinate,
            button,
            count,
            modifier_keys,
        }),
        "mouse_down" | "down" => Action::MouseDown(agent::MouseDownAction { button }),
        "mouse_up" | "up" => Action::MouseUp(agent::MouseUpAction { button }),
        "drag" => Action::Drag(agent::DragAction {
            path,
            button,
            ..Default::default()
        }),
        "scroll" => Action::Scroll(agent::ScrollAction {
            coordinate,
            direction,
            amount,
            modifier_keys,
        }),
        "type" => Action::Type(agent::TypeAction { text: typed }),
        "key" => Action::Key(agent::KeyAction {
            key,
            hold_duration_ms: duration,
            ..Default::default()
        }),
        "wait" => Action::Wait(agent::WaitAction {
            duration_ms: duration.unwrap_or_default(),
        }),
        "screenshot" => Action::Screenshot(agent::ScreenshotAction {}),
        "cursor_position" | "cursor" => Action::CursorPosition(agent::CursorPositionAction {}),
        _ => return Err(format!("unsupported computer use action type: {kind}")),
    };
    Ok(agent::ComputerUseAction {
        action: Some(action),
    })
}

/// The actions of a `ComputerUse` call. Unlike most arguments these are taken
/// strictly: a wrongly typed field fails the call rather than moving the mouse.
pub fn computer_actions(arguments: &str) -> Result<Vec<agent::ComputerUseAction>, String> {
    let input = args::decode(arguments)?;
    list(&input, "actions")?
        .iter()
        .map(|item| action(&object(item)?))
        .collect()
}
