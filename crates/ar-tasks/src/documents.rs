//! Agent Hub's app-wide Markdown library. Ticket links live on the tickets.

mod store;

pub use store::{
    Applied, DocAction, Op, Place, Written, backlinks, document, folder_path, folders, keep_plan_document, list,
    plan_of, version, versions,
};
pub(crate) use store::{
    add_version, archive_plan, hosted_folder, link_plan, name_hosted_folder, new_plan_document, next_document,
    prune_hosted_folder, put_plan_version, require_document,
};

use std::fmt;
use std::str::FromStr;

use ar_data::Entity;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::model::{Actor, number, strip_key};
use crate::projects::ProjectId;
use crate::remote::Host;

/// A document's stable key, such as DOC-3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DocId(pub u64);

impl DocId {
    pub const PREFIX: &str = "DOC-";

    pub fn key(self) -> String {
        self.to_string()
    }
}

impl fmt::Display for DocId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", Self::PREFIX, self.0)
    }
}

impl FromStr for DocId {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        strip_key(text, Self::PREFIX)
            .and_then(number)
            .filter(|number| *number > 0)
            .map(Self)
            .ok_or_else(|| format!("{text} isn't a document key, such as DOC-3"))
    }
}

impl Serialize for DocId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for DocId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

/// A stable numeric ID. No parent means the library root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FolderId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: FolderId,
    pub name: String,
    pub parent: Option<FolderId>,
    pub order: u64,
    /// The host whose documents it holds, for a folder the sync keeps: that host's own folder, or with a
    /// `project` that project's. Nobody else changes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<Host>,
    /// The project whose documents it holds. Theirs is their folder's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
}

impl Folder {
    /// Whether the sync keeps it: it isn't renamed, moved, deleted or filled by hand.
    pub fn is_kept(&self) -> bool {
        self.host.is_some()
    }
}

impl Entity for Folder {
    const KIND: &'static str = "doc_folder";

    fn id(&self) -> String {
        self.id.0.to_string()
    }
}

/// Which location to list. A folder includes its direct documents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FolderFilter {
    #[default]
    All,
    Root,
    Folder(FolderId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocState {
    Active,
    Archived,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub id: DocId,
    pub title: String,
    pub folder: Option<FolderId>,
    pub state: DocState,
    /// Whether this document was explicitly restored, even after its action log entry expires.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restored: bool,
    pub author: Actor,
    /// Unix seconds.
    pub created: i64,
    pub updated: i64,
    pub latest: u32,
    /// Where it lives when it's on a host; none for a local document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<crate::remote::Remote>,
}

impl Entity for Document {
    const KIND: &'static str = "document";

    fn id(&self) -> String {
        self.id.key()
    }
}

/// An immutable Markdown snapshot. Numbered from 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocVersion {
    pub document: DocId,
    pub n: u32,
    pub text: String,
    pub author: Actor,
    /// Unix seconds.
    pub written: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl DocVersion {
    fn storage_key(document: DocId, n: u32) -> String {
        format!("{document}.{n:010}")
    }
}

impl Entity for DocVersion {
    const KIND: &'static str = "doc_version";

    fn id(&self) -> String {
        Self::storage_key(self.document, self.n)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocLink {
    pub key: DocId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[cfg(test)]
mod tests;
