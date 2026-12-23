use log::{error, warn};
use tauri::{AppHandle, Manager, Window, WindowEvent};
use crate::{AppState, InstanceActivity};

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
}

/// Quit when the splash screen is closed by hand, as from the taskbar: the main
/// window is still hidden, and would keep the launcher running unseen.
///
/// The main window is only hidden while a game runs, so the launcher goes on
/// telling other computers about it until [`quit_if_closed`] ends it.
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else { return };
    if window.label() == SPLASH_LABEL {
        window.app_handle().exit(0);
    } else if a_game_runs(window.app_handle()) {
        match window.hide() {
            Ok(()) => api.prevent_close(),
            Err(e) => warn!("cannot hide the window, so the launcher quits: {e}"),
        }
    }
}

/// Quit once the last game ends, if the main window was closed meanwhile.
pub fn quit_if_closed(app: &AppHandle) {
    let closed = app.get_webview_window("main").is_some_and(|main| matches!(main.is_visible(), Ok(false)));
    if closed && !a_game_runs(app) {
        app.exit(0);
    }
}

fn a_game_runs(app: &AppHandle) -> bool {
    app.state::<AppState>().instance_activity.lock().unwrap().values()
        .any(|activity| matches!(activity, InstanceActivity::Running(_)))
}
