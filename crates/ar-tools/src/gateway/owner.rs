//! Whom a program is started for, as a server's arguments may say.

use std::path::PathBuf;

use super::browser;

/// The thread (or the app itself) a server is started for. A server's
/// arguments may have `${AGENT_HUB_THREAD}` for its name,
/// `${AGENT_HUB_SCRATCH}` for its folder outside the repo, and
/// `${AGENT_HUB_BROWSER_INIT}` for the script the browser's server runs in
/// each tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The ticket's key, the bot's name or the chat's title.
    pub name: String,
    pub scratch: PathBuf,
}

impl Owner {
    /// The value of `variable`, if it's one of these.
    pub fn variable(&self, variable: &str) -> Option<String> {
        match variable {
            "AGENT_HUB_THREAD" => Some(self.name.clone()),
            "AGENT_HUB_SCRATCH" => Some(self.scratch.display().to_string()),
            "AGENT_HUB_BROWSER_INIT" => self.browser_init(),
            _ => None,
        }
    }

    /// The script, written down where the server finds it.
    fn browser_init(&self) -> Option<String> {
        let path = self.scratch.join("browser").join("init.cjs");
        let current = std::fs::read(&path).is_ok_and(|there| there == browser::INIT.as_bytes());
        if !current && let Err(err) = ar_store::durable::write_atomic(&path, browser::INIT.as_bytes()) {
            tracing::warn!("Could not write the browser's script to {}: {err}", path.display());
            return None;
        }
        Some(path.display().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browsers_arguments_are_the_threads_own() {
        let folder = tempfile::tempdir().unwrap();
        let owner = Owner { name: "Tidy the “docs”".into(), scratch: folder.path().join("scratch") };
        let filled: Vec<String> = browser::command()
            .1
            .iter()
            .map(|arg| ar_agents::mcp::expand(arg, &|variable| owner.variable(variable)))
            .collect();
        assert!(filled.iter().all(|arg| !arg.contains("${")), "{filled:?}");
        assert!(filled.contains(&"--session-name=Tidy the “docs”".to_owned()));
        let init = filled.iter().find_map(|arg| arg.strip_prefix("--init-page=")).unwrap();
        assert_eq!(std::fs::read_to_string(init).unwrap(), browser::INIT);
        assert!(init.starts_with(&owner.scratch.display().to_string()));
        assert_eq!(owner.variable("HOME"), None);
    }
}
