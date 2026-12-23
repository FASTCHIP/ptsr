//! Explicit file interchange actions. The desktop receives only approved profile metadata.
use crate::Protocol;
use std::path::PathBuf;
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum Source {
    #[default]
    NativeJson,
    MobaBookmarks,
    PuttyReg,
    LocalProtected,
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ExportFormat {
    NativeJson,
    LocalProtected,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub name: String,
    pub folder: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub tags: Vec<String>,
}
pub enum Operation {
    /// Portable copies use a one-shot passphrase, never an OS vault credential.
    PreviewPortable {
        request: u64,
        path: PathBuf,
        passphrase: crate::SecretText,
    },
    ExportPortable {
        request: u64,
        path: PathBuf,
        passphrase: crate::SecretText,
    },
    Preview {
        request: u64,
        path: PathBuf,
        format: Source,
    },
    Apply {
        request: u64,
        selected: Vec<usize>,
        /// Zero-based indices in the matching preview's declared folder list.
        selected_folders: Vec<usize>,
    },
    Cancel {
        request: u64,
    },
    Export {
        request: u64,
        path: PathBuf,
        format: ExportFormat,
    },
}
/// Actionable reasons for a failed preview; never infer these from display text.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PreviewIssue {
    Busy,
    FileAccess,
    StorageUnavailable,
    ProtectedCopy,
    PortableCopy,
}
#[derive(Debug)]
pub enum ResultEvent {
    Preview {
        request: u64,
        rows: Vec<Row>,
        folders: Vec<String>,
        folder_tags: std::collections::BTreeMap<String, Vec<String>>,
        skipped: usize,
    },
    Applied {
        request: u64,
        added: usize,
        folders_added: usize,
    },
    Exported {
        request: u64,
    },
    Rejected {
        request: u64,
        preview_issue: Option<PreviewIssue>,
        message: String,
    },
}
impl ResultEvent {
    pub fn request(&self) -> u64 {
        match self {
            Self::Preview { request, .. }
            | Self::Applied { request, .. }
            | Self::Exported { request }
            | Self::Rejected { request, .. } => *request,
        }
    }
}
