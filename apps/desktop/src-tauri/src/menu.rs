//! Native menu: every app shortcut lives here. Custom items are
//! forwarded to the UI as a `menu` event carrying the item id.

use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::{AppHandle, Emitter, Wry};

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
    let window = SubmenuBuilder::new(app, "Window")
        .minimize()
        .fullscreen()
        .build()?;

    MenuBuilder::new(app)
        .items(&[&app_menu, &edit, &session.build()?, &window])
        .build()
}

pub fn forward(app: &AppHandle, id: &str) {
    let _ = app.emit("menu", id);
}
