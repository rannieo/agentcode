mod commands;
mod menu;
mod observer;
mod panel;
mod tail;

use std::time::Duration;

use pty_host::PtyHost;
use tauri::{Manager, RunEvent, WindowEvent};

fn specta_builder() -> tauri_specta::Builder<tauri::Wry> {
    use commands::*;
    use specta_typescript::{define, semantic::Configuration};
    tauri_specta::Builder::new()
        .commands(tauri_specta::collect_commands![
            state_load,
            menu::menu_ready,
            layout_save,
            settings_save,
            db_info,
            db_clear,
            project_add,
            project_pick,
            project_delete,
            project_is_repo,
            project_losses,
            config_set,
            session_create,
            session_delete,
            session_losses,
            diff_files,
            diff_file,
            diff_watch,
            git_state,
            git_commit,
            git_push,
            git_open_pr,
            clipboard_write,
            clipboard_read,
            activity_watch,
            session_start,
            pty_write,
            pty_write_binary,
            pty_resize,
            pty_set_visible,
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
    // Claude hook on Linux (see observer::HOOK_COMMAND): forward stdin, never start a GUI.
    if std::env::args().nth(1).as_deref() == Some("--hook") {
        let session = std::env::var("AGENTCODE_SESSION").unwrap_or_default();
        if let Some(sock) = std::env::var_os("AGENTCODE_SOCK") {
            let _ = observer::forward_hook(&session, sock.as_ref(), std::io::stdin().lock());
        }
        return;
    }
    // Crash safety for sessions: our own executable, told each session's process group;
    // when this process dies in any way it kills what's left (pty_host::run_reaper).
    if std::env::args().nth(1).as_deref() == Some("--reaper") {
        pty_host::run_reaper(std::io::stdin().lock());
        return;
    }
    let builder = specta_builder();
    #[cfg(debug_assertions)]
    export_bindings(&builder);

    std::thread::spawn(commands::session_env);

    tauri::Builder::default()
        .manage(match std::env::current_exe() {
            Ok(exe) => {
                let mut reaper = std::process::Command::new(exe);
                reaper.arg("--reaper");
                PtyHost::with_reaper(reaper)
            }
            Err(_) => PtyHost::new(),
        })
        .manage(std::sync::Mutex::new(menu::NewSessionShortcut::default()))
        .invoke_handler(builder.invoke_handler())
        .menu(menu::build)
        .on_menu_event(|app, e| menu::forward(app, e.id().as_ref()))
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            app.manage(store::Store::open(&dir.join("agentcode.db"))?);
            app.manage(observer::Observer::start(app.handle(), &dir)?);
            app.manage(panel::Panel::start(app.handle())?);
            Ok(())
        })
        // macOS: the red close button hides the window and sessions keep running; only
        // Cmd+Q quits, the Dock brings it back. Linux has no Dock to bring it back, so
        // closing the window quits (and closes the sessions).
        .on_window_event(|window, event| {
            if cfg!(target_os = "macos")
                && let WindowEvent::CloseRequested { api, .. } = event
            {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("build tauri app")
        .run(|app, event| match event {
            #[cfg(target_os = "macos")]
            RunEvent::Reopen { .. } => {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
            RunEvent::Exit => {
                app.state::<PtyHost>().close_all(Duration::from_millis(500));
                app.state::<observer::Observer>().shutdown();
            }
            _ => {}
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
