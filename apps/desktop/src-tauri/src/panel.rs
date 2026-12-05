//! Step 5 right panel:
//! - Changes: `git diff` of the shown session, refreshed from FSEvents on its folder, only
//!   while the panel shows it.
//! - Activity: tool calls read from the CLI's own transcript (Claude) or rollout (Codex),
//!   followed with kqueue while shown. Nothing is stored and no hooks are added.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use notify::Watcher;
use serde_json::Value;
use store::Agent;
use tauri::{AppHandle, Emitter, Runtime, Wry};

use crate::observer::read_lines;
use crate::tail::Tail;

/// FSEvents bursts (a build, a checkout) become one refresh.
const DIFF_SETTLE: Duration = Duration::from_millis(300);

/// One tool call, as the CLI recorded it. A call arrives as a start event (`tool` set) and
/// later a finish event (`ok` set) with the same id.
#[derive(Debug, Clone, PartialEq, serde::Serialize, specta::Type)]
pub struct ToolEvent {
    pub id: String,
    pub tool: Option<String>,
    /// A file path or the first line of a command, cut short.
    pub target: Option<String>,
    /// RFC 3339, from the CLI.
    pub at: String,
    /// false: the tool reported an error.
    pub ok: Option<bool>,
}

#[derive(Clone, serde::Serialize)]
struct ActivityUpdate {
    id: u32,
    events: Vec<ToolEvent>,
}

struct Followed {
    id: u32,
    agent: Agent,
    path: PathBuf,
    offset: u64,
}

pub struct Panel<R: Runtime = Wry> {
    app: AppHandle<R>,
    diff: Mutex<Option<(u32, notify::RecommendedWatcher)>>,
    activity: Arc<Mutex<Option<Followed>>>,
    tail: Tail,
}

impl<R: Runtime> Panel<R> {
    pub fn start(app: &AppHandle<R>) -> std::io::Result<Self> {
        let activity: Arc<Mutex<Option<Followed>>> = Arc::default();
        let followed = activity.clone();
        let handle = app.clone();
        let tail = Tail::start(move |path| {
            let mut f = followed.lock().unwrap();
            let Some(f) = f.as_mut().filter(|f| f.path == path) else {
                return;
            };
            let events = parse(f.agent, &read_lines(&f.path, &mut f.offset));
            if !events.is_empty() {
                let _ = handle.emit("activity", ActivityUpdate { id: f.id, events });
            }
        })?;
        Ok(Self {
            app: app.clone(),
            diff: Mutex::default(),
            activity,
            tail,
        })
    }

    /// Emit `diff-changed` (the session id) after changes under `root` settle. `root` None
    /// stops watching session `id` (and nothing else: a late stop can't undo a newer start).
    pub fn watch_diff(&self, id: u32, root: Option<PathBuf>) -> notify::Result<()> {
        let mut slot = self.diff.lock().unwrap();
        let Some(root) = root else {
            if slot.as_ref().is_some_and(|(cur, _)| *cur == id) {
                *slot = None; // dropping the watcher stops its stream
            }
            return Ok(());
        };
        *slot = None;
        let app = self.app.clone();
        let pending = Arc::new(AtomicBool::new(false));
        let mut w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            if ev.paths.iter().any(|p| affects_diff(p)) && !pending.swap(true, Ordering::AcqRel) {
                let (app, pending) = (app.clone(), pending.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(DIFF_SETTLE);
                    pending.store(false, Ordering::Release);
                    let _ = app.emit("diff-changed", id);
                });
            }
        })?;
        w.watch(&root, notify::RecursiveMode::Recursive)?;
        *slot = Some((id, w));
        Ok(())
    }

    /// Follow session `id`'s transcript and return what it holds so far. `file` None (stop,
    /// or no transcript yet) stops following `id` only, and returns None.
    pub fn watch_activity(
        &self,
        id: u32,
        file: Option<(Agent, PathBuf)>,
    ) -> Option<Vec<ToolEvent>> {
        let mut slot = self.activity.lock().unwrap();
        if (file.is_some() || slot.as_ref().is_some_and(|f| f.id == id))
            && let Some(old) = slot.take()
        {
            self.tail.unfollow(&old.path);
        }
        let (agent, path) = file?;
        let mut offset = 0;
        let events = parse(agent, &read_lines(&path, &mut offset));
        self.tail.follow(&path);
        *slot = Some(Followed {
            id,
            agent,
            path,
            offset,
        });
        Some(events)
    }
}

/// Changes to the work tree, and to what HEAD and the index point at. Not the rest of `.git`
/// (objects, logs): those follow from the parts that matter.
fn affects_diff(p: &Path) -> bool {
    let mut parts = p.components().map(|c| c.as_os_str());
    if !parts.any(|c| c == ".git") {
        return true;
    }
    matches!(
        parts.next().and_then(|c| c.to_str()),
        Some("HEAD" | "index" | "refs") | None
    )
}

fn parse(agent: Agent, lines: &[String]) -> Vec<ToolEvent> {
    let mut out = Vec::new();
    for line in lines {
        match agent {
            Agent::Claude => claude_events(line, &mut out),
            Agent::Codex => codex_events(line, &mut out),
            Agent::Shell => {}
        }
    }
    out
}

/// First non-empty line, at most 120 characters.
fn short(s: &str) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    match line.char_indices().nth(120) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_owned(),
    }
}

/// The input field that says what a tool touched.
fn target_of(input: &Value) -> Option<String> {
    [
        "file_path",
        "notebook_path",
        "path",
        "command",
        "cmd",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
        "skill",
    ]
    .iter()
    .find_map(|k| input.get(k)?.as_str())
    .or_else(|| input.pointer("/questions/0/question")?.as_str())
    .map(short)
}

/// Claude transcript: `tool_use` in assistant messages, `tool_result` in user messages.
fn claude_events(line: &str, out: &mut Vec<ToolEvent>) {
    if !line.contains("\"tool_") {
        return; // most lines; skip the JSON parse
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let at = v["timestamp"].as_str().unwrap_or_default();
    let Some(content) = v.pointer("/message/content").and_then(Value::as_array) else {
        return;
    };
    for c in content {
        let s = |k: &str| c[k].as_str().map(str::to_owned);
        match c["type"].as_str() {
            Some("tool_use") => out.extend(s("id").map(|id| ToolEvent {
                id,
                tool: s("name"),
                target: target_of(&c["input"]),
                at: at.into(),
                ok: None,
            })),
            Some("tool_result") => out.extend(s("tool_use_id").map(|id| ToolEvent {
                id,
                tool: None,
                target: None,
                at: at.into(),
                ok: Some(!c["is_error"].as_bool().unwrap_or(false)),
            })),
            _ => {}
        }
    }
}

/// Codex rollout: `*_call` response items, then `*_call_output` with the same call_id.
fn codex_events(line: &str, out: &mut Vec<ToolEvent>) {
    if !line.contains("_call") {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let p = &v["payload"];
    let (Some(kind), Some(id)) = (p["type"].as_str(), p["call_id"].as_str()) else {
        return;
    };
    let at = v["timestamp"].as_str().unwrap_or_default().to_owned();
    let id = id.to_owned();
    let name = p["name"].as_str().map(str::to_owned);
    let event = match kind {
        "function_call" => {
            let args = p["arguments"].as_str().unwrap_or_default();
            let target = serde_json::from_str::<Value>(args)
                .ok()
                .and_then(|a| target_of(&a))
                .or_else(|| Some(short(args)));
            ToolEvent {
                id,
                tool: name,
                target,
                at,
                ok: None,
            }
        }
        "custom_tool_call" => {
            let input = p["input"].as_str().unwrap_or_default();
            let (tool, target) = codex_script(input);
            ToolEvent {
                id,
                tool: tool.or(name),
                target: Some(target),
                at,
                ok: None,
            }
        }
        "local_shell_call" => {
            let cmd = p.pointer("/action/command").and_then(Value::as_array);
            let target = cmd.map(|c| {
                short(
                    &c.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" "),
                )
            });
            ToolEvent {
                id,
                tool: Some("shell".into()),
                target,
                at,
                ok: None,
            }
        }
        k if k.ends_with("_call_output") => ToolEvent {
            id,
            tool: None,
            target: None,
            at,
            ok: Some(codex_ok(&p["output"])),
        },
        _ => return,
    };
    out.push(event);
}

/// Codex's `exec` tool runs a script that calls tools (`tools.exec_command({cmd:"ls"})`).
/// Name the first tool it calls and its command; otherwise the script's first line.
fn codex_script(input: &str) -> (Option<String>, String) {
    let tool = input.split_once("tools.").map(|(_, rest)| {
        rest.chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect::<String>()
    });
    // The command is a JS string literal; JSON reads the common (double-quoted) form.
    let cmd = input.split_once("cmd:").and_then(|(_, rest)| {
        serde_json::Deserializer::from_str(rest.trim_start())
            .into_iter::<String>()
            .next()?
            .ok()
    });
    (
        tool.filter(|t| !t.is_empty()),
        short(cmd.as_deref().unwrap_or(input)),
    )
}

/// Failed if the script failed or any command it ran exited non-zero.
fn codex_ok(output: &Value) -> bool {
    let text = match output {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    if text.starts_with("Script failed") {
        return false;
    }
    !text.split("\"exit_code\":").skip(1).any(|rest| {
        let code: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        code.parse::<i64>().is_ok_and(|c| c != 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(id: &str, tool: Option<&str>, target: Option<&str>, ok: Option<bool>) -> ToolEvent {
        ToolEvent {
            id: id.into(),
            tool: tool.map(Into::into),
            target: target.map(Into::into),
            at: "t".into(),
            ok,
        }
    }

    #[test]
    fn claude_transcript_tool_calls() {
        let lines = [
            r#"{"type":"user","timestamp":"t","message":{"content":"hi"}}"#,
            r#"{"type":"assistant","timestamp":"t","message":{"content":[{"type":"text","text":"x"},{"type":"tool_use","id":"a","name":"Bash","input":{"command":"ls -la\nmore","description":"List"}},{"type":"tool_use","id":"b","name":"Edit","input":{"file_path":"/p/x.rs"}}]}}"#,
            r#"{"type":"user","timestamp":"t","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"ok","is_error":false},{"type":"tool_result","tool_use_id":"b","content":"no","is_error":true}]}}"#,
            r#"{"type":"assistant","timestamp":"t","message":{"content":[{"type":"tool_use","id":"q","name":"AskUserQuestion","input":{"questions":[{"question":"Which color?"}]}}]}}"#,
        ]
        .map(String::from);
        assert_eq!(
            parse(Agent::Claude, &lines),
            [
                ev("a", Some("Bash"), Some("ls -la"), None),
                ev("b", Some("Edit"), Some("/p/x.rs"), None),
                ev("a", None, None, Some(true)),
                ev("b", None, None, Some(false)),
                ev("q", Some("AskUserQuestion"), Some("Which color?"), None),
            ]
        );
    }

    #[test]
    fn codex_rollout_tool_calls() {
        let lines = [
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1","name":"exec","input":"text(await tools.exec_command({cmd:\"ls /\",sandbox_permissions:\"require_escalated\"}))"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1","output":[{"type":"input_text","text":"Script completed\nOutput:\n"},{"type":"input_text","text":"{\"chunk_id\":\"1\",\"exit_code\":0}"}]}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"function_call","call_id":"c2","name":"wait","arguments":"{\"cell_id\":\"g2:1\"}"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"function_call_output","call_id":"c2","output":"{\"exit_code\":1}"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c3","name":"exec","input":"const cmds=[\"a\"]\nfor (const c of cmds) {}"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c3","output":"Script failed\nboom"}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"task_complete"}}"#,
        ]
        .map(String::from);
        assert_eq!(
            parse(Agent::Codex, &lines),
            [
                ev("c1", Some("exec_command"), Some("ls /"), None),
                ev("c1", None, None, Some(true)),
                ev("c2", Some("wait"), Some("{\"cell_id\":\"g2:1\"}"), None),
                ev("c2", None, None, Some(false)),
                ev("c3", Some("exec"), Some("const cmds=[\"a\"]"), None),
                ev("c3", None, None, Some(false)),
            ]
        );
    }

    #[test]
    fn short_targets_and_diff_relevance() {
        assert_eq!(short("\n  first  \nsecond"), "first");
        assert_eq!(short(&"é".repeat(130)).chars().count(), 121);
        assert!(affects_diff(Path::new("/r/src/a.rs")));
        assert!(affects_diff(Path::new("/r/.git/index")));
        assert!(affects_diff(Path::new("/r/.git/refs/heads/main")));
        assert!(!affects_diff(Path::new("/r/.git/objects/ab/cd")));
    }
}
