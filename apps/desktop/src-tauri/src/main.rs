use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use pty_host::{PtyHost, SessionId, SpawnOpts};
use tauri::ipc::{Channel, InvokeResponseBody, IpcResponse};
use tauri::{Manager, RunEvent, State};

/// Raw PTY output. Sent as an ArrayBuffer, never JSON-encoded.
#[derive(specta::Type)]
struct PtyBytes(Vec<u8>);

impl IpcResponse for PtyBytes {
    fn body(self) -> tauri::Result<InvokeResponseBody> {
        Ok(InvokeResponseBody::Raw(self.0))
    }
}

type CmdResult<T> = Result<T, String>;

fn err(e: impl ToString) -> String {
    e.to_string()
}

#[derive(Clone, Copy, serde::Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
enum Agent {
    Shell,
    Claude,
    Codex,
}

fn user_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
}

/// Resolved once per run; warmed at startup so the first spawn rarely waits.
fn login_path() -> Option<&'static str> {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| pty_host::login_path(&user_shell()))
        .as_deref()
}

// async: may block on the login-shell PATH lookup, so keep it off the main thread.
#[tauri::command(async)]
#[specta::specta]
fn pty_spawn(
    host: State<'_, PtyHost>,
    agent: Agent,
    cols: u16,
    rows: u16,
    on_data: Channel<PtyBytes>,
    on_exit: Channel<u32>,
) -> CmdResult<SessionId> {
    // Agents get no extra flags: native behavior, permissions untouched.
    let (program, args) = match agent {
        Agent::Shell => (user_shell(), vec!["-l".into()]),
        Agent::Claude => ("claude".into(), vec![]),
        Agent::Codex => ("codex".into(), vec![]),
    };
    // Note: $HOME until projects/worktrees give sessions a real cwd (steps 3 and 5).
    let cwd = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/".into());
    let mut env = Vec::new();
    if let Some(path) = login_path() {
        env.push(("PATH".into(), path.into()));
    }
    // Finder-launched apps get no LANG; without it zsh/CLIs mangle UTF-8.
    if std::env::var_os("LANG").is_none() {
        env.push(("LANG".into(), "en_US.UTF-8".into()));
    }
    let opts = SpawnOpts {
        program,
        args,
        cwd,
        env,
        cols,
        rows,
    };
    host.spawn(
        opts,
        Box::new(move |bytes| {
            let _ = on_data.send(PtyBytes(bytes));
        }),
        Box::new(move |code| {
            let _ = on_exit.send(code);
        }),
    )
    .map_err(err)
}

#[tauri::command]
#[specta::specta]
fn pty_write(host: State<'_, PtyHost>, id: SessionId, data: String) -> CmdResult<()> {
    host.write(id, data.as_bytes()).map_err(err)
}

/// xterm's onBinary (legacy X10 mouse reports): bytes that aren't valid UTF-8.
#[tauri::command]
#[specta::specta]
fn pty_write_binary(host: State<'_, PtyHost>, id: SessionId, data: Vec<u8>) -> CmdResult<()> {
    host.write(id, &data).map_err(err)
}

#[tauri::command]
#[specta::specta]
fn pty_resize(host: State<'_, PtyHost>, id: SessionId, cols: u16, rows: u16) -> CmdResult<()> {
    host.resize(id, cols, rows).map_err(err)
}

#[tauri::command]
#[specta::specta]
fn pty_close(host: State<'_, PtyHost>, id: SessionId) -> CmdResult<()> {
    host.close(id).map_err(err)
}

fn specta_builder() -> tauri_specta::Builder<tauri::Wry> {
    use specta_typescript::{define, semantic::Configuration};
    tauri_specta::Builder::new()
        .commands(tauri_specta::collect_commands![
            pty_spawn,
            pty_write,
            pty_write_binary,
            pty_resize,
            pty_close
        ])
        .semantic_types(Configuration::default().define::<PtyBytes>(
            |_| define("ArrayBuffer").into(),
            None,
            None,
        ))
}

#[cfg(any(debug_assertions, test))]
fn export_bindings(builder: &tauri_specta::Builder<tauri::Wry>) {
    builder
        .export(
            specta_typescript::Typescript::default(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../src/bindings.ts"),
        )
        .expect("export ts bindings");
}

fn main() {
    let builder = specta_builder();
    #[cfg(debug_assertions)]
    export_bindings(&builder);

    std::thread::spawn(login_path);

    tauri::Builder::default()
        .manage(PtyHost::new())
        .invoke_handler(builder.invoke_handler())
        .build(tauri::generate_context!())
        .expect("build tauri app")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                app.state::<PtyHost>().close_all(Duration::from_millis(500));
            }
        });
}

#[cfg(test)]
mod tests {
    /// `cargo test` regenerates src/bindings.ts; CI fails if it drifts from git.
    #[test]
    fn export_bindings() {
        super::export_bindings(&super::specta_builder());
    }
}
