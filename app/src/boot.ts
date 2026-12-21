// Loaded before the app: reports UI errors to the desktop app's terminal
// (`[fortling ui] ...` in `npm run tauri dev`), since a page that fails to start
// shows nothing but a blank window.
import { invoke, isTauri } from "@tauri-apps/api/core";

export function report(message: string) {
  if (isTauri()) invoke("ui_log", { message }).catch(() => {});
}

window.addEventListener("error", (e) => {
  const where = e.filename ? ` at ${e.filename}:${e.lineno}:${e.colno}` : "";
  report(`error: ${e.message}${where}${e.error?.stack ? `\n${e.error.stack}` : ""}`);
});
window.addEventListener("unhandledrejection", (e) => {
  const r = e.reason as { stack?: string } | undefined;
  report(`unhandled rejection: ${r?.stack ?? String(e.reason)}`);
});
report("page script started");
