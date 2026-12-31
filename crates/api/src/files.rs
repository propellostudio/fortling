//! The user's own files and folders shared with the agent (`/v1/files`, D80).

use serde::{Deserialize, Serialize};

pub use fortling_spec::auth::{SharedFile, SharedKind};

/// The warning shown wherever entries are added.
pub const WARNING: &str = "The agent can read everything in the files and folders you add, \
including files you add to them later, and can send it to its model provider or any allowed \
host. Secret detection will miss some things.";

/// Body of `PUT /v1/files` and `POST /v1/files/check`: the whole list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FilesUpdate {
    pub files: Vec<SharedFile>,
}

/// What the list would share now.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FilesReport {
    pub entries: Vec<EntryReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryReport {
    #[serde(flatten)]
    pub entry: SharedFile,
    /// Why none of the entry is shared.
    pub error: Option<String>,
    pub files: Vec<FileReport>,
    /// Parts of a folder that are skipped, and why.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReport {
    /// As in [`SharedFile::include`].
    pub path: String,
    pub bytes: u64,
    /// Why it looks secret, if it does.
    pub flagged: Option<String>,
    pub shared: bool,
}
