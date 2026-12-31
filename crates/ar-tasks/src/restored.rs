//! What follows from restoring a backup, in one step ([`Settle`]): nothing of it goes on by itself, and nothing is
//! sent to Linear or GitHub (`ar_store::restored` has the threads and bots).

use std::path::PathBuf;

use ar_data::{Action, Actor, Refused, Tx};
use ar_store::backups;
use ar_store::restored::{self, Restored};

use crate::connection::{ConnectionAction, connections};
use crate::data::invalid;
use crate::pull_request_git::{MergeClaim, PullRequestGitRequest};

/// Why what waited to be sent wasn't, for the lists of what isn't.
pub const HELD: &str = "Not sent: this data was restored from a backup";

/// Puts data just restored to rest, before anything reads it. Done again, it changes nothing.
#[derive(Debug, Clone)]
pub struct Settle {
    /// When the backup was made (Unix seconds), and of which data folder.
    pub made: i64,
    pub from: String,
    /// The data folder it's in now.
    pub to: PathBuf,
}

impl Action for Settle {
    fn name(&self) -> &'static str {
        "backup.restored"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if *tx.actor() != Actor::App {
            return Err(Refused::NotAllowed("Only the app restores a backup".into()));
        }
        if restored::is_settled(&tx.read(), self.made, &self.from).map_err(invalid)? {
            return Ok(());
        }
        tx.unobserved();
        restored::settle(tx, &self.from, &self.to)?;
        backups::forget(tx);
        // The user connects Linear and GitHub again, and then sends or discards what waited themselves.
        for connection in connections(&tx.read()).map_err(invalid)? {
            ConnectionAction::Disconnect { host: connection.host }.apply(tx)?;
        }
        tx.hold_unsent(
            &[crate::Host::Linear.key(), crate::Host::Github.key(), crate::hosted::publish::GIT_PUSH],
            HELD,
        )?;
        // An agent waits for no answer to these any more.
        for claim in tx.read().all::<MergeClaim>().map_err(invalid)? {
            tx.delete::<MergeClaim>(&claim.id);
        }
        for request in tx.read().all::<PullRequestGitRequest>().map_err(invalid)? {
            tx.delete::<PullRequestGitRequest>(&request.review.key());
        }
        tx.put(&Restored { made: self.made, from: self.from.clone(), at: tx.now() });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
