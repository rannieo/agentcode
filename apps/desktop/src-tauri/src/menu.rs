//! Native menu: every app shortcut lives here. Custom items are
//! forwarded to the UI as a `menu` event carrying the item id.

use std::sync::Mutex;

use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::{AppHandle, Emitter, Manager, State, Wry};

/// One shortcut per action: Cmd on macOS. On Linux, Ctrl+Shift and Alt+digit, so plain
/// Ctrl (EOF, delete word, interrupt...) always reaches the terminal.
fn key(id: &str) -> String {
    let mac = cfg!(target_os = "macos");
    let k = match id {
        "new-session" => "T",
        "add-project" => "O",
        "close-session" => "W",
        "split-right" => "D",
        "split-down" => {
            return (if mac {
                "CmdOrCtrl+Shift+D"
            } else {
                "Ctrl+Shift+E"
            })
            .into();
        }
        "toggle-panel" => "Backslash",
        "review-changes" => "G",
        "command-palette" => "K",
        "settings" => "Comma",
        "copy" => "C",
        "paste" => "V",
        "quit" => "Q",
        _ => match id.strip_prefix("session-") {
            Some(n) if mac => return format!("CmdOrCtrl+{n}"),
            Some(n) => return format!("Alt+{n}"),
            None => return String::new(),
        },
    };
    if mac {
        format!("CmdOrCtrl+{k}")
    } else {
        format!("Ctrl+Shift+{k}")
    }
}

pub fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let item = |id: &str, text: &str| {
        let b = MenuItemBuilder::with_id(id, text);
        match key(id) {
            k if k.is_empty() => b.build(app),
            k => b.accelerator(k).build(app),
        }
    };
    let mac = cfg!(target_os = "macos");

    let mut app_menu = SubmenuBuilder::new(app, "AgentCode")
        .about(None)
        .separator()
        .item(&item("settings", "Settings…")?)
        .separator();
    app_menu = if mac {
        app_menu.hide().hide_others().separator().quit()
    } else {
        app_menu.item(&item("quit", "Quit")?)
    };
    // macOS: the system's own editing items. Linux: their Ctrl+C/V would never reach the
    // terminal, so copy/paste are Ctrl+Shift+C/V and handled by the UI.
    let edit = if mac {
        SubmenuBuilder::new(app, "Edit")
            .undo()
            .redo()
            .separator()
            .cut()
            .copy()
            .paste()
            .select_all()
            .build()?
    } else {
        SubmenuBuilder::new(app, "Edit")
            .item(&item("copy", "Copy")?)
            .item(&item("paste", "Paste")?)
            .build()?
    };
    let mut session = SubmenuBuilder::new(app, "Session")
        .item(&item("new-session", "New Session")?)
        .item(&item("add-project", "Add Project…")?)
        .item(&item("close-session", "Close Session")?)
        .separator()
        .item(&item("split-right", "Split Right")?)
        .item(&item("split-down", "Split Down")?)
        .separator();
    for n in 1..=9 {
        session = session.item(&item(&format!("session-{n}"), &format!("Session {n}"))?);
    }
    let view = SubmenuBuilder::new(app, "View")
        .item(&item("command-palette", "Command Palette…")?)
        .separator()
        .item(&item("toggle-panel", "Changes and Activity")?)
        .item(&item("review-changes", "Review Changes")?)
        .build()?;
    let mut window = SubmenuBuilder::new(app, "Window").minimize();
    if mac {
        window = window.fullscreen();
    }
    let help = SubmenuBuilder::new(app, "Help")
        .item(&item("show-guide", "Getting Started")?)
        .build()?;

    MenuBuilder::new(app)
        .items(&[
            &app_menu.build()?,
            &edit,
            &session.build()?,
            &view,
            &window.build()?,
            &help,
        ])
        .build()
}

// The native menu can receive shortcuts before the webview has installed its listener.
#[derive(Default)]
pub enum NewSessionShortcut {
    #[default]
    Starting,
    Pending,
    Ready,
}

impl NewSessionShortcut {
    fn request(&mut self) -> bool {
        if matches!(self, Self::Ready) {
            return true;
        }
        *self = Self::Pending;
        false
    }

    fn finish_startup(&mut self) -> bool {
        matches!(std::mem::replace(self, Self::Ready), Self::Pending)
    }
}

pub fn forward(app: &AppHandle, id: &str) {
    if id == "quit" {
        return app.exit(0);
    }
    if id == "new-session"
        && !app
            .state::<Mutex<NewSessionShortcut>>()
            .lock()
            .unwrap()
            .request()
    {
        return;
    }
    let _ = app.emit("menu", id);
}

/// Called after the project/layout restore and native menu listener registration.
#[tauri::command]
#[specta::specta]
pub fn menu_ready(
    app: AppHandle,
    shortcut: State<'_, Mutex<NewSessionShortcut>>,
) -> Result<(), String> {
    if shortcut.lock().unwrap().finish_startup() {
        app.emit("menu", "new-session")
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{NewSessionShortcut, key};

    #[test]
    fn shortcuts_leave_plain_ctrl_to_the_terminal() {
        let ids = [
            "new-session",
            "add-project",
            "close-session",
            "split-right",
            "split-down",
            "toggle-panel",
            "review-changes",
            "command-palette",
            "settings",
            "session-1",
            "session-9",
        ];
        for id in ids {
            let k = key(id);
            if cfg!(target_os = "macos") {
                assert!(k.starts_with("CmdOrCtrl+"), "{id}: {k}");
            } else {
                assert!(
                    k.starts_with("Ctrl+Shift+") || k.starts_with("Alt+"),
                    "{id}: {k}"
                );
            }
        }
        if cfg!(target_os = "linux") {
            assert_eq!(key("copy"), "Ctrl+Shift+C");
            assert_eq!(key("session-3"), "Alt+3");
        }
    }

    #[test]
    fn startup_shortcuts_open_once_and_later_shortcuts_still_work() {
        let mut shortcut = NewSessionShortcut::default();
        assert!(!shortcut.request());
        assert!(!shortcut.request());
        assert!(shortcut.finish_startup());
        assert!(!shortcut.finish_startup());
        assert!(shortcut.request());
        assert!(shortcut.request());

        let mut idle = NewSessionShortcut::default();
        assert!(!idle.finish_startup());
        assert!(idle.request());
    }
}
