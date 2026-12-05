//! System tray icon: restore, the two capture entry points, settings, quit.

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

use super::state::CoreRef;
use super::{classic, lifecycle, sessions, webviews};

fn core_of(app: &AppHandle) -> Option<CoreRef> {
    app.try_state::<CoreRef>().map(|s| s.inner().clone())
}

/// Window work must not run inside the tray callback (it is on the UI thread).
fn run<F, Fut>(app: &AppHandle, f: F)
where
    F: FnOnce(CoreRef) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    if let Some(core) = core_of(app) {
        tauri::async_runtime::spawn(async move { f(core).await });
    }
}

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Show Snipa", true, None::<&str>)?;
    let new_window = MenuItem::with_id(app, "new_window", "New Window", true, None::<&str>)?;
    let snip = MenuItem::with_id(app, "snip", "Classic snip", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "Settings", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Snipa", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &PredefinedMenuItem::separator(app)?, &new_window, &snip, &settings, &PredefinedMenuItem::separator(app)?, &quit])?;
    let mut builder = TrayIconBuilder::with_id("snipa").tooltip("Snipa").menu(&menu).show_menu_on_left_click(false);
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => run(app, |core| async move { lifecycle::restore(&core) }),
            "new_window" => run(app, |core| async move {
                if let Err(e) = sessions::start_new_window(&core).await {
                    sessions::report(&core, "New Window", e.message);
                }
            }),
            "snip" => run(app, |core| async move {
                if let Err(e) = classic::start(&core, None, None).await {
                    sessions::report(&core, "Snip failed", e.message);
                }
            }),
            "settings" => run(app, |core| async move {
                let _ = webviews::open_settings(&core, None, None);
            }),
            "quit" => run(app, |core| async move { lifecycle::quit(&core).await }),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                run(tray.app_handle(), |core| async move { lifecycle::restore(&core) });
            }
        })
        .build(app)?;
    Ok(())
}
