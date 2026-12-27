fn main() {
    // List every command so Tauri generates an `allow-<command>` permission for
    // each and denies any command a capability does not grant. Only the
    // windows' UI webviews get them (capabilities/default.json); preview webviews
    // load untrusted code and get none.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "ui_log",
            "daemon_status",
            "daemon_restart",
            "agents_list",
            "agent_update",
            "auth_list",
            "auth_connect",
            "github_origin",
            "github_status",
            "github_connect",
            "resolve_spec",
            "repo_check",
            "init_preview",
            "init_save",
            "projects_get",
            "project_restore",
            "project_show",
            "project_opened",
            "project_closed",
            "sessions_list",
            "session_stop",
            "open_repo",
            "session_log",
            "allow_host_preview",
            "allow_host_save",
            "settings_load",
            "settings_draft",
            "settings_preview",
            "settings_save",
            "terminal_attach",
            "terminal_input",
            "terminal_resize",
            "terminal_restart",
            "terminal_detach",
            "paste_clipboard",
            "attach_paths",
            "preview_list",
            "preview_set_rewrite",
            "preview_show",
            "preview_bounds",
            "preview_hide",
            "preview_reload",
            "preview_open_external",
        ]),
    ))
    .expect("tauri build");
}
