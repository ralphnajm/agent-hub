//! What the app keeps on disk, under the XDG base directories and never in
//! the user's repositories: settings, each repo's threads, the tool
//! calls it always allows, the file versions the operator reviewed and the
//! agents' plan usage.

pub mod apps;
pub mod automation_events;
pub mod automation_pending;
pub mod automations;
pub mod backups;
pub mod bot_avatar;
pub mod bots;
pub mod durable;
pub mod git_content;
pub mod git_data;
pub mod git_fetch;
pub mod git_graph;
pub mod git_history;
pub mod git_refs;
pub mod git_search;
pub mod git_working;
pub mod instance;
pub mod links;
pub mod mcp;
pub mod policy;
pub mod processes;
pub mod quoting;
pub mod restored;
pub mod reviewed;
pub mod settings;
pub mod shim;
pub mod storage_sweep;
pub mod thread_data;
pub mod threads;
pub use ar_data::ui_state;
pub mod usage;
pub mod worktree_sweep;

#[cfg(test)]
mod testing {
    /// `text`, a path or a trigger with `repo:`, with its paths whole on Windows too, where they start at a drive.
    pub fn whole(text: &str) -> String {
        if !cfg!(windows) {
            text.to_owned()
        } else if text.starts_with('/') {
            format!("C:{text}")
        } else {
            text.replace("repo:/", "repo:C:/").replace("repo:\"/", "repo:\"C:/")
        }
    }
}
