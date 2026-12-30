use log::{error, warn};
use tauri::{AppHandle, Manager, Window, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use crate::AppState;

/// The window shown from launch until the main one has its frontend mounted.
const SPLASH_LABEL: &str = "splashscreen";

/// Swap the splash screen for the main window. The frontend calls this once it
/// has mounted, so the main window, hidden until then, is never seen blank.
#[tauri::command]
pub fn close_splashscreen(app: AppHandle) {
    let Some(main) = app.get_webview_window("main") else {
        error!("no main window to show in place of the splash screen");
        return;
    };
    // Shown before the splash goes, so the screen is never left empty between.
    if let Err(e) = main.show() {
        error!("cannot show the main window: {e}");
    }
    if let Err(e) = main.set_focus() {
        warn!("cannot focus the main window: {e}");
    }
    if let Some(splash) = app.get_webview_window(SPLASH_LABEL) {
        // Not `close`, whose close request would read as the user quitting.
        if let Err(e) = splash.destroy() {
            warn!("cannot close the splash screen: {e}");
        }
    }
    let notice = app.state::<AppState>().reset_notice.lock().unwrap().take();
    if let Some(text) = notice {
        app.dialog().message(text).title("Yaminabe Launcher").kind(MessageDialogKind::Warning).parent(&main).show(|_| {});
    }
}

/// Bring the main window forward when the launcher is started a second time.
/// Behind the splash screen it is still hidden, and shows itself soon.
pub fn show_running_launcher(app: &AppHandle) {
    let Some(main) = app.get_webview_window("main") else { return };
    if !main.is_visible().unwrap_or(true) { return; }
    if let Err(e) = main.unminimize().and_then(|()| main.set_focus()) {
        warn!("cannot bring the main window forward: {e}");
    }
}

/// Quit when the splash screen is closed by hand, as from the taskbar: the main
/// window is still hidden, and would keep the launcher running unseen.
///
/// The main window is only minimized while a game runs or an instance is being
/// changed: quitting would stop telling other computers about the game, or
/// leave a modpack half upgraded.
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else { return };
    if window.label() == SPLASH_LABEL {
        window.app_handle().exit(0);
    } else if is_busy(window.app_handle()) {
        match window.minimize() {
            Ok(()) => api.prevent_close(),
            Err(e) => warn!("cannot minimize the window, so the launcher quits: {e}"),
        }
    }
}

fn is_busy(app: &AppHandle) -> bool {
    !app.state::<AppState>().instance_activity.lock().unwrap().is_empty()
}
