//! Desktop backend. In M0 it only resolves specs through the shared `agentd-spec`
//! crate; from M1 on it becomes a thin client of the daemon's Unix socket and holds
//! no state that agent.yaml does not.

use std::path::PathBuf;

use serde::Serialize;

#[derive(Serialize)]
struct ResolvedView {
    #[serde(flatten)]
    resolved: agentd_spec::Resolved,
    warnings: Vec<String>,
}

#[tauri::command]
fn resolve_spec(repo: String, profile: Option<String>) -> Result<ResolvedView, String> {
    let path = PathBuf::from(repo).join(agentd_spec::SPEC_FILE_NAME);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (resolved, _, warnings) =
        agentd_spec::resolve(&text, profile.as_deref()).map_err(|e| e.to_string())?;
    Ok(ResolvedView { resolved, warnings })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![resolve_spec])
        .run(tauri::generate_context!())
        .expect("error while running agentd app");
}
