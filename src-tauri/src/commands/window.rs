use std::time::Duration;

use log::{error, warn};
use tauri::{AppHandle, Manager, Window, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use crate::AppState;

/// The window shown from launch until the main one has its frontend mounted.
const SPLASH_LABEL: &str = "splashscreen";

/// How long the frontend may take to mount before the user is asked. Generous, as
/// a debug build takes about 8 s even on a fast computer.
const START_LIMIT: Duration = Duration::from_secs(30);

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

/// Offer to quit while the splash screen stays up, as it does for good if the
/// frontend fails to start. It has no close button of its own.
pub fn watch_splashscreen(app: AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(START_LIMIT);
        let Some(splash) = app.get_webview_window(SPLASH_LABEL) else { return };
        warn!("the frontend has not started after {} s", START_LIMIT.as_secs());
        let quit = app
            .dialog()
            .message("The launcher is taking longer than usual to start. If waiting does not help, quit and start it again.")
            .title("Yaminabe Launcher")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom("Quit".to_string(), "Keep waiting".to_string()))
            .parent(&splash)
            .blocking_show();
        // It may have started behind the message.
        if quit && app.get_webview_window(SPLASH_LABEL).is_some() {
            app.exit(0);
            return;
        }
    });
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
