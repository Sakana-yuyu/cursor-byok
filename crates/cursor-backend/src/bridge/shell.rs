//! The Shell tool: its arguments, and running it under a chosen interpreter.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_proto::agent::v1 as agent;
use serde_json::Value;

use super::args::{self, Args};

const PROFILES: [&str; 5] = ["powershell", "pwsh", "cmd", "git-bash", "wsl"];
const DEFAULT_TIMEOUT: i32 = 30_000;

/// The instruction for a Shell call.
pub(super) fn instruction(args: &Args, tool_call_id: String) -> Result<agent::ShellArgs, String> {
    let text = |keys: &[&str]| args::string(args, keys).trim().to_string();
    let command = text(&["command"]);
    let profile = profile(args::string(args, &["profile"]))?;
    if command.is_empty() {
        return Err("Shell command is required".into());
    }
    let timeout = match args::int64(args, &["block_until_ms", "blockUntilMS"])? {
        None => DEFAULT_TIMEOUT,
        Some(wait) => i32::try_from(wait)
            .ok()
            .filter(|&wait| wait >= 0)
            .ok_or("Shell block_until_ms is out of range")?,
    };
    let notification = notification(args)?;
    let command = match profile {
        "auto" => command,
        profile => under_profile(profile, &command)?,
    };
    let trimmed = command.trim();
    let mut words = trimmed.split_whitespace();
    let parsed = words.next().map(|name| agent::ShellCommandParsingResult {
        executable_commands: vec![agent::shell_command_parsing_result::ExecutableCommand {
            name: name.to_string(),
            args: words
                .map(
                    |word| agent::shell_command_parsing_result::ExecutableCommandArg {
                        r#type: "word".into(),
                        value: word.into(),
                    },
                )
                .collect(),
            full_text: trimmed.to_string(),
        }],
        ..Default::default()
    });
    let description = text(&["description"]);
    Ok(agent::ShellArgs {
        working_directory: text(&["working_directory", "workingDirectory"]),
        timeout,
        tool_call_id,
        simple_commands: (!trimmed.is_empty())
            .then(|| trimmed.to_string())
            .into_iter()
            .collect(),
        parsing_result: parsed,
        file_output_threshold_bytes: Some(40_000),
        timeout_behavior: agent::TimeoutBehavior::Background.into(),
        hard_timeout: Some(86_400_000),
        description: (!description.is_empty()).then_some(description),
        output_notification: notification,
        requested_sandbox_policy: sandbox(args),
        command,
        ..Default::default()
    })
}

fn profile(value: &str) -> Result<&'static str, String> {
    let value = value.trim().to_lowercase();
    if value.is_empty() || value == "auto" {
        return Ok("auto");
    }
    PROFILES
        .iter()
        .find(|&&known| known == value)
        .copied()
        .ok_or_else(|| {
            "Shell profile must be one of auto, powershell, pwsh, cmd, git-bash, wsl".into()
        })
}

fn sandbox(args: &Args) -> Option<agent::SandboxPolicy> {
    let permissions = args.get("required_permissions")?.as_array()?;
    let asked = |name: &str| permissions.iter().any(|p| p.as_str() == Some(name));
    let kind = if asked("all") {
        agent::sandbox_policy::Type::InsecureNone
    } else if asked("full_network") {
        agent::sandbox_policy::Type::WorkspaceReadwrite
    } else {
        return None;
    };
    Some(agent::SandboxPolicy {
        r#type: kind.into(),
        network_access: Some(true),
        ..Default::default()
    })
}

/// Ignored unless both a pattern and a reason are given.
fn notification(args: &Args) -> Result<Option<agent::ShellOutputNotificationConfig>, String> {
    let given = |key: &str| args.get(key).filter(|v| !v.is_null());
    let Some(raw) = given("notify_on_output").or_else(|| given("notifyOnOutput")) else {
        return Ok(None);
    };
    let Value::Object(items) = raw else {
        return Err("notify_on_output must be an object".into());
    };
    let pattern = args::string(items, &["pattern"]).trim().to_string();
    let reason = args::string(items, &["reason"]).trim().to_string();
    if pattern.is_empty() || reason.is_empty() {
        return Ok(None);
    }
    let debounce = args::float(items, &["debounce_ms", "debounceMs"])?;
    Ok(Some(agent::ShellOutputNotificationConfig {
        pattern,
        reason,
        // Seconds, and no more often than every five.
        debounce: debounce.map(|ms| (ms / 1000.0).max(5.0)),
        notification_limit: args::int32(items, &["notification_limit", "notificationLimit"])?,
    }))
}

/// Finds a program on `PATH`.
fn find_program(name: &str) -> Option<PathBuf> {
    let suffixed = if cfg!(windows) && !name.contains('.') {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(&suffixed))
        .find(|path| path.is_file())
}

fn git_bash() -> Option<PathBuf> {
    let beside_git = find_program("git.exe").and_then(|git| {
        let directory = git.parent()?;
        [
            Some(directory.join("bash.exe")),
            directory.parent().map(|p| p.join("bin").join("bash.exe")),
        ]
        .into_iter()
        .flatten()
        .find(|path| path.is_file())
    });
    beside_git.or_else(|| {
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .iter()
            .filter_map(std::env::var_os)
            .flat_map(|root| {
                let root = PathBuf::from(root);
                [
                    root.join("Git").join("bin").join("bash.exe"),
                    root.join("Programs")
                        .join("Git")
                        .join("bin")
                        .join("bash.exe"),
                ]
            })
            .find(|path| path.is_file())
    })
}

/// The interpreter and its arguments, reading the script from stdin.
fn interpreter(profile: &str) -> Option<(PathBuf, &'static [&'static str])> {
    const POWERSHELL: &[&str] = &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "-"];
    const BASH: &[&str] = &["--noprofile", "--norc", "-s"];
    let windows = cfg!(windows);
    match profile {
        "powershell" | "pwsh" => find_program(profile).map(|path| (path, POWERSHELL)),
        "cmd" if windows => find_program("cmd").map(|path| (path, &["/d", "/q"][..])),
        "git-bash" if windows => git_bash().map(|path| (path, BASH)),
        "git-bash" => find_program("bash").map(|path| (path, BASH)),
        "wsl" if windows => find_program("wsl").map(|path| (path, &["sh", "-s"][..])),
        _ => None,
    }
}

fn under_profile(profile: &str, command: &str) -> Result<String, String> {
    let (target, arguments) = interpreter(profile)
        .ok_or_else(|| format!("Shell profile {profile:?} is unavailable on this machine"))?;
    if !cfg!(windows) {
        let quoted = format!("'{}'", path_text(&target).replace('\'', r#"'"'"'"#));
        return Ok(format!(
            "printf '%s' '{}' | base64 -d | {quoted} {}",
            STANDARD.encode(command),
            arguments.join(" ")
        ));
    }
    let launcher = ["powershell.exe", "pwsh.exe"]
        .into_iter()
        .find(|name| find_program(name).is_some())
        .ok_or_else(|| {
            format!(
                "Shell profile {profile:?} requires powershell or pwsh as the safe Windows launcher"
            )
        })?;
    Ok(windows_launch(
        launcher,
        profile,
        &path_text(&target),
        arguments,
        command,
    ))
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Feeds the command to the interpreter's stdin from an encoded PowerShell
/// script, so that no layer of quoting can change it.
fn windows_launch(
    launcher: &str,
    profile: &str,
    target: &str,
    arguments: &[&str],
    command: &str,
) -> String {
    let mut command = command.to_string();
    if profile == "cmd" && !command.ends_with('\n') {
        command.push_str("\r\n");
    }
    let escape = |value: &str| value.replace('\'', "''");
    let script = format!(
        "$c=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{}'));$i=[Diagnostics.ProcessStartInfo]::new();$i.FileName='{}';$i.Arguments='{}';$i.UseShellExecute=$false;$i.CreateNoWindow=$true;$i.RedirectStandardInput=$true;$p=[Diagnostics.Process]::new();$p.StartInfo=$i;[void]$p.Start();$p.StandardInput.Write($c);$p.StandardInput.Close();$p.WaitForExit();exit $p.ExitCode",
        STANDARD.encode(command),
        escape(target),
        escape(&arguments.join(" ")),
    );
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!(
        "{launcher} -NoLogo -NoProfile -NonInteractive -EncodedCommand {}",
        STANDARD.encode(utf16)
    )
}
