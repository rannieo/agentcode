//! Native menu: every app shortcut lives here. Custom items are
//! forwarded to the UI as a `menu` event carrying the item id.

use std::sync::Mutex;

use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::{AppHandle, Emitter, Manager, State, Wry};

pub fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let item = |id: &str, text: &str, accel: &str| {
        MenuItemBuilder::with_id(id, text)
            .accelerator(accel)
            .build(app)
    };

    let app_menu = SubmenuBuilder::new(app, "AgentCode")
        .about(None)
        .separator()
        .hide()
        .hide_others()
        .separator()
        .quit()
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let mut session = SubmenuBuilder::new(app, "Session")
        .item(&item("new-session", "New Session", "CmdOrCtrl+T")?)
        .item(&item("add-project", "Add Project…", "CmdOrCtrl+O")?)
        .item(&item("close-session", "Close Session", "CmdOrCtrl+W")?)
        .separator()
        .item(&item("split-right", "Split Right", "CmdOrCtrl+D")?)
        .item(&item("split-down", "Split Down", "CmdOrCtrl+Shift+D")?)
        .separator();
    for n in 1..=9 {
        session = session.item(&item(
            &format!("session-{n}"),
            &format!("Session {n}"),
            &format!("CmdOrCtrl+{n}"),
        )?);
    }
    let view = SubmenuBuilder::new(app, "View")
        .item(&item(
            "toggle-panel",
            "Changes and Activity",
            "CmdOrCtrl+Backslash",
        )?)
        .build()?;
    let window = SubmenuBuilder::new(app, "Window")
        .minimize()
        .fullscreen()
        .build()?;

    MenuBuilder::new(app)
        .items(&[&app_menu, &edit, &session.build()?, &view, &window])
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
    use super::NewSessionShortcut;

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
