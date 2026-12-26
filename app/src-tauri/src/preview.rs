//! The preview pane: a child webview of a UI window showing a dev server
//! from the sandbox.
//!
//! The previewed app is untrusted code. It is never an iframe in the main UI:
//! it gets its own webview (labelled by [`label`]) on its own origin
//! (`http://<session>-<port>.localhost:<preview port>`), which
//! - no capability names (capabilities/default.json grants by webview label
//!   `main` and `main-*` only, never by window), so every IPC call from it is
//!   refused;
//! - is incognito: no cookies or storage persist, and none are shared with the
//!   main UI (whose origin differs anyway);
//! - can only navigate within preview URLs; new windows and downloads are
//!   refused. "Open in browser" hands a validated preview URL to the system
//!   browser.

use tauri::webview::{NewWindowResponse, WebviewBuilder};
use tauri::{LogicalPosition, LogicalSize, Manager, Url, Webview, WebviewUrl, Window};

/// Label of the preview webview in the window labelled `window`. It must never
/// match the capability's `main` or `main-*`.
fn label(window: &str) -> String {
    format!("preview-{window}")
}

fn existing(window: &Window) -> Option<Webview> {
    window.app_handle().get_webview(&label(window.label()))
}

/// Whether `url` is a preview URL of this daemon: plain http, a single
/// `<session>-<port>.localhost` label, and the daemon's preview port.
pub fn is_preview_url(url: &Url, preview_port: u16) -> bool {
    if url.scheme() != "http"
        || url.port() != Some(preview_port)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let Some(label) = host.strip_suffix(".localhost") else {
        return false;
    };
    let Some((session, port)) = label.rsplit_once('-') else {
        return false;
    };
    !label.contains('.')
        && !session.is_empty()
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

pub fn parse(url: &str, preview_port: u16) -> Result<Url, String> {
    let u = Url::parse(url).map_err(|e| format!("{url}: {e}"))?;
    if is_preview_url(&u, preview_port) {
        Ok(u)
    } else {
        Err(format!("{url} is not a fortling preview URL"))
    }
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// `window.innerHeight` of the main webview, to find where its page
    /// starts in the window.
    #[serde(rename = "viewportHeight")]
    pub viewport_height: f64,
}

impl Bounds {
    fn clamped(self) -> Self {
        Self {
            x: self.x.max(0.0),
            y: self.y.max(0.0),
            width: self.width.max(1.0),
            height: self.height.max(1.0),
            ..self
        }
    }

    /// From the main page's coordinates to the window's. `window_height` is
    /// the window's content height in logical pixels. On macOS that area runs
    /// under the title bar while the page starts below it, so a child webview
    /// placed at page coordinates would sit too high, over the controls.
    fn in_window(self, window_height: f64) -> Self {
        Self {
            y: self.y + (window_height - self.viewport_height).max(0.0),
            ..self
        }
    }
}

/// `bounds` as the preview webview must be placed. Only macOS needs the title
/// bar offset: elsewhere the difference in heights can be a menu bar, which
/// child webviews are already placed below.
fn resolve(window: &Window, bounds: Bounds) -> Result<Bounds, String> {
    let b = bounds.clamped();
    if !cfg!(target_os = "macos") {
        return Ok(b);
    }
    let size = window.inner_size().map_err(|e| e.to_string())?;
    let scale = window.scale_factor().map_err(|e| e.to_string())?;
    Ok(b.in_window(size.to_logical::<f64>(scale).height))
}

/// Show `url` in the preview webview at `bounds` (CSS pixels of the UI
/// webview, which fills the window), creating it on first use.
pub fn show(window: &Window, url: Url, preview_port: u16, bounds: Bounds) -> Result<(), String> {
    let b = resolve(window, bounds)?;
    if let Some(w) = existing(window) {
        let same = w.url().map(|u| u == url).unwrap_or(false);
        if !same {
            w.navigate(url).map_err(|e| e.to_string())?;
        }
        place(&w, b)?;
        return w.show().map_err(|e| e.to_string());
    }
    let builder = WebviewBuilder::new(label(window.label()), WebviewUrl::External(url))
        .incognito(true)
        .disable_drag_drop_handler()
        .on_navigation(move |u| is_preview_url(u, preview_port) || u.as_str() == "about:blank")
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(|_, _| false);
    window
        .add_child(
            builder,
            LogicalPosition::new(b.x, b.y),
            LogicalSize::new(b.width, b.height),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn place(w: &tauri::Webview, b: Bounds) -> Result<(), String> {
    w.set_position(LogicalPosition::new(b.x, b.y))
        .and_then(|_| w.set_size(LogicalSize::new(b.width, b.height)))
        .map_err(|e| e.to_string())
}

pub fn set_bounds(window: &Window, bounds: Bounds) -> Result<(), String> {
    match existing(window) {
        Some(w) => place(&w, resolve(window, bounds)?),
        None => Ok(()),
    }
}

pub fn hide(window: &Window) -> Result<(), String> {
    match existing(window) {
        Some(w) => w.hide().map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

pub fn reload(window: &Window) -> Result<(), String> {
    match existing(window) {
        Some(w) => w.reload().map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

/// Open a (validated) preview URL in the system browser.
pub fn open_external(url: &Url) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("/usr/bin/open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    cmd.arg(url.as_str())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("opening the browser: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_move_below_the_title_bar() {
        let b = Bounds {
            x: 600.0,
            y: 101.0,
            width: 500.0,
            height: 400.0,
            viewport_height: 772.0,
        };
        assert_eq!(b.in_window(800.0).y, 129.0);
        // Full screen, or no inset: unchanged. Never moved up.
        assert_eq!(b.in_window(772.0).y, 101.0);
        assert_eq!(b.in_window(700.0).y, 101.0);
    }

    #[test]
    fn only_preview_urls_pass() {
        let ok = |s: &str| is_preview_url(&Url::parse(s).unwrap(), 7770);
        assert!(ok("http://fortling-app-1a2b3c4d-5173.localhost:7770/"));
        assert!(ok(
            "http://fortling-app-1a2b3c4d-5173.localhost:7770/src/main.ts?t=1#x"
        ));
        for bad in [
            "https://fortling-app-1a2b3c4d-5173.localhost:7770/",
            "http://fortling-app-1a2b3c4d-5173.localhost:7771/",
            "http://fortling-app-1a2b3c4d-5173.localhost/",
            "http://localhost:7770/",
            "http://localhost:1420/", // the app's own dev server
            "http://tauri.localhost:7770/",
            "http://ipc.localhost:7770/",
            "http://a.fortling-app-5173.localhost:7770/",
            "http://fortling-app-5173.localhost.evil.com:7770/",
            "http://user@fortling-app-5173.localhost:7770/",
            "http://127.0.0.1:7770/",
            "tauri://localhost/",
            "ipc://localhost/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
        ] {
            assert!(!ok(bad), "{bad}");
        }
        assert!(parse("http://s-1.localhost:7770/", 7770).is_ok());
        assert!(parse("not a url", 7770).is_err());
    }

    /// Preview webviews must get no IPC: the capability is scoped to the UI
    /// *webviews*. Granting by window would also cover child webviews of
    /// those windows, and `remote` would open IPC to remote origins.
    #[test]
    fn capability_is_scoped_to_the_ui_webviews() {
        let cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
        assert!(cap.get("windows").is_none(), "grant by webview, not window");
        assert!(cap.get("remote").is_none(), "no IPC for remote origins");
        assert_eq!(cap["webviews"], serde_json::json!(["main", "main-*"]));
        for window in ["main", "main-2"] {
            assert!(!label(window).starts_with("main"));
        }
        let caps = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/capabilities"))
            .unwrap()
            .count();
        assert_eq!(caps, 1, "one capability file, reviewed here");
    }
}
