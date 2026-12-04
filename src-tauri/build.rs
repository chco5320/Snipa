fn main() {
    // PerMonitorV2 DPI awareness + common-controls v6 are declared in the embedded manifest (PRD §2.3.4).
    let windows = tauri_build::WindowsAttributes::new().app_manifest(include_str!("snipa.exe.manifest"));
    let attrs = tauri_build::Attributes::new().windows_attributes(windows);
    tauri_build::try_build(attrs).expect("failed to run tauri-build");
}
