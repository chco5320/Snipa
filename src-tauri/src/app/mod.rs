//! Tauri glue: app bootstrap, shared state, webview windows, the session manager that wires
//! capture -> Quick-Context -> inference -> chat, and every `#[tauri::command]`.

/// Start the app (called from `main.rs`).
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            tauri::WebviewWindowBuilder::new(app, "island", tauri::WebviewUrl::App("index.html?view=island".into()))
                .title("Snipa")
                .inner_size(520.0, 56.0)
                .decorations(false)
                .transparent(true)
                .always_on_top(true)
                .shadow(false)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Snipa");
}
