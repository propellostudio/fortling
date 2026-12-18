fn main() {
    // List every command so Tauri generates an `allow-<command>` permission for
    // each and denies any command a capability does not grant. Only the main
    // webview gets them (capabilities/default.json); preview webviews (M4) load
    // untrusted code and get none.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "resolve_spec",
            "open_repo",
            "terminal_attach",
            "terminal_input",
            "terminal_resize",
            "terminal_restart",
            "terminal_detach",
        ]),
    ))
    .expect("tauri build");
}
