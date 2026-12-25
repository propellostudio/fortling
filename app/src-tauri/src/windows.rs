//! The app's windows: one project each (D73). Which window shows which project
//! lives here, in the app, because it is a window preference (D63): the daemon
//! knows sessions, not windows.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, LogicalPosition, Manager, WebviewWindowBuilder, Window};

/// Labels of UI windows (and of their UI webviews) are `main` and `main-<n>`.
/// capabilities/default.json grants IPC to exactly these webview labels.
const FIRST: &str = "main";
/// Each new window is this far down and right of the one it came from.
const CASCADE: f64 = 28.0;

/// A project the app opened (with a valid agent.yaml).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Project {
    pub repo: String,
    pub profile: Option<String>,
}

struct Entry {
    label: String,
    /// Reopened in this window at the next launch.
    project: Option<Project>,
    /// The folder the window shows now. Differs from `project` while it offers
    /// to create an agent.yaml, and after that was declined.
    showing: Option<String>,
}

#[derive(Default)]
struct State {
    windows: Vec<Entry>,
    created: u32,
    focused: Option<String>,
}

impl State {
    fn add(&mut self, project: Option<Project>) -> String {
        self.created += 1;
        let label = match self.created {
            1 => FIRST.to_string(),
            n => format!("{FIRST}-{n}"),
        };
        self.windows.push(Entry {
            label: label.clone(),
            project,
            showing: None,
        });
        label
    }

    fn get(&mut self, label: &str) -> Option<&mut Entry> {
        self.windows.iter_mut().find(|w| w.label == label)
    }

    /// `label` now shows `repo`, unless another window does: then its label.
    fn show(&mut self, label: &str, repo: Option<String>) -> Option<String> {
        if repo.is_some()
            && let Some(other) = self
                .windows
                .iter()
                .find(|w| w.label != label && w.showing == repo)
        {
            return Some(other.label.clone());
        }
        if let Some(w) = self.get(label) {
            w.showing = repo;
        }
        None
    }

    /// Forget a window. False if it was the last one, which is kept: closing it
    /// quits the app, and the next launch reopens its project.
    fn close(&mut self, label: &str) -> bool {
        if self.windows.len() < 2 {
            return false;
        }
        self.windows.retain(|w| w.label != label);
        true
    }

    /// The window a menu action is for.
    fn active(&self) -> Option<String> {
        self.focused
            .as_ref()
            .filter(|f| self.windows.iter().any(|w| w.label == **f))
            .or(self.windows.last().map(|w| &w.label))
            .cloned()
    }

    fn open_projects(&self) -> Vec<Project> {
        let mut open: Vec<Project> = vec![];
        for p in self.windows.iter().filter_map(|w| w.project.as_ref()) {
            if !open.iter().any(|o| o.repo == p.repo) {
                open.push(p.clone());
            }
        }
        open
    }
}

pub struct Windows {
    state: Mutex<State>,
    /// Held while the app runs. `None` in a second copy of the app, which starts
    /// with an empty window and leaves the first one's list of windows alone.
    lock: Option<File>,
}

impl Windows {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            state: Mutex::default(),
            lock: lock(config_dir),
        }
    }

    /// The projects to reopen at the next launch; `None`: not ours to record.
    pub fn open_projects(&self) -> Option<Vec<Project>> {
        self.lock.as_ref()?;
        Some(self.state.lock().unwrap().open_projects())
    }

    /// Create the windows of the last run, or one empty window.
    pub fn restore(&self, app: &AppHandle, projects: Vec<Project>) -> tauri::Result<()> {
        let mut projects: Vec<_> = match self.lock {
            Some(_) => projects.into_iter().map(Some).collect(),
            None => vec![],
        };
        if projects.is_empty() {
            projects.push(None);
        }
        let mut from = None;
        for p in projects {
            from = Some(self.create(app, p, from.as_ref())?);
        }
        Ok(())
    }

    /// File › New Window: an empty window next to the active one.
    pub fn open_new(&self, app: &AppHandle) -> tauri::Result<()> {
        let from = self.active().and_then(|l| app.get_window(&l));
        self.create(app, None, from.as_ref()).map(|_| ())
    }

    fn create(
        &self,
        app: &AppHandle,
        project: Option<Project>,
        from: Option<&Window>,
    ) -> tauri::Result<Window> {
        let mut config = app.config().app.windows[0].clone();
        config.label = self.state.lock().unwrap().add(project);
        let mut builder = WebviewWindowBuilder::from_config(app, &config)?;
        // Otherwise the system places it. Linux reports 0,0 for a window that is
        // not placed yet (at launch), and always on Wayland.
        if let Some(w) = from
            && let (Ok(p), Ok(scale)) = (w.outer_position(), w.scale_factor())
            && (p.x, p.y) != (0, 0)
        {
            let p: LogicalPosition<f64> = p.to_logical(scale);
            builder = builder.position(p.x + CASCADE, p.y + CASCADE);
        }
        match builder.build() {
            Ok(w) => Ok(w.as_ref().window()),
            Err(e) => {
                let mut s = self.state.lock().unwrap();
                s.windows.retain(|w| w.label != config.label);
                Err(e)
            }
        }
    }

    pub fn active(&self) -> Option<String> {
        self.state.lock().unwrap().active()
    }

    pub fn focused(&self, label: &str) {
        self.state.lock().unwrap().focused = Some(label.to_string());
    }

    /// Whether the list of open projects changed.
    pub fn close(&self, label: &str) -> bool {
        self.state.lock().unwrap().close(label)
    }

    pub fn show(&self, label: &str, repo: Option<String>) -> Option<String> {
        self.state.lock().unwrap().show(label, repo)
    }

    pub fn project(&self, label: &str) -> Option<Project> {
        self.state.lock().unwrap().get(label)?.project.clone()
    }

    pub fn set_project(&self, label: &str, project: Option<Project>) {
        if let Some(w) = self.state.lock().unwrap().get(label) {
            w.project = project;
        }
    }
}

/// Take the lock that marks the first running copy of the app. The system
/// releases it when the process ends, however it ends.
fn lock(config_dir: &Path) -> Option<File> {
    std::fs::create_dir_all(config_dir).ok()?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(config_dir.join("app.lock"))
        .ok()?;
    // SAFETY: a valid descriptor, open for the duration of the call.
    let taken = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    taken.then_some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(repo: &str) -> Project {
        Project {
            repo: repo.into(),
            profile: None,
        }
    }

    fn repos(s: &State) -> Vec<String> {
        s.open_projects().into_iter().map(|p| p.repo).collect()
    }

    #[test]
    fn a_project_is_shown_by_one_window() {
        let mut s = State::default();
        let (a, b) = (s.add(None), s.add(None));
        assert_eq!((a.as_str(), b.as_str()), ("main", "main-2"));
        assert_eq!(s.show(&a, Some("/x".into())), None);
        // Again in the same window (another profile): fine.
        assert_eq!(s.show(&a, Some("/x".into())), None);
        assert_eq!(s.show(&b, Some("/x".into())), Some(a.clone()));
        // Closed there: free for the other window. Two empty windows are fine.
        assert_eq!(s.show(&a, None), None);
        assert_eq!(s.show(&b, None), None);
        assert_eq!(s.show(&b, Some("/x".into())), None);
    }

    #[test]
    fn closing_a_window_forgets_its_project_except_the_last() {
        let mut s = State::default();
        let (a, b) = (s.add(Some(project("/x"))), s.add(Some(project("/y"))));
        assert_eq!(repos(&s), ["/x", "/y"]);
        assert!(s.close(&a));
        assert_eq!(repos(&s), ["/y"]);
        assert!(!s.close(&b));
        assert_eq!(repos(&s), ["/y"]);
        // Labels are not reused: a late event of a closed window is not
        // taken for the new one's.
        assert_eq!(s.add(None), "main-3");
    }

    #[test]
    fn menu_actions_go_to_the_window_last_focused() {
        let mut s = State::default();
        assert_eq!(s.active(), None);
        let (a, b) = (s.add(None), s.add(None));
        s.focused = Some(a.clone());
        assert_eq!(s.active(), Some(a.clone()));
        s.close(&a);
        assert_eq!(s.active(), Some(b));
    }

    #[test]
    fn a_project_is_reopened_once() {
        let mut s = State::default();
        s.add(Some(project("/x")));
        s.add(Some(project("/x")));
        s.add(None);
        assert_eq!(repos(&s), ["/x"]);
    }

    #[test]
    fn a_second_copy_of_the_app_leaves_the_list_alone() {
        let dir = std::env::temp_dir().join(format!("fortling-windows-{}", std::process::id()));
        let first = Windows::new(&dir);
        assert_eq!(first.open_projects(), Some(vec![]));
        assert_eq!(Windows::new(&dir).open_projects(), None);
        drop(first);
        assert_eq!(Windows::new(&dir).open_projects(), Some(vec![]));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
