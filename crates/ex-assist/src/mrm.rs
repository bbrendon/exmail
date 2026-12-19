//! The Managed Folder Assistant's schedule.
//!
//! The pass itself (`ElcTagSubAssistant`, the tag synchronizers and `ExpirationTagEnforcer`) lives in
//! [`ex_directory::mrm`], where `Start-ManagedFolderAssistant` runs it too. This loop wakes up every
//! [`CHECKPOINT`] and processes the mailboxes whose last pass is a work cycle old.

use std::time::Duration;

use ex_store::Store;
use tracing::{debug, warn};

/// `ELCAssistant` `WorkCycleCheckpoint`: how often the schedule looks for mailboxes that are due.
pub const CHECKPOINT: Duration = Duration::from_secs(3600);
/// Delay before the first look, so a restart does not start with a burst of deletes.
const STARTUP_DELAY: Duration = Duration::from_secs(120);

/// One look at the mailboxes: the ones with a policy (or a leftover configuration) that are due.
pub async fn run_once(store: &Store, force: bool) -> usize {
    let done = ex_directory::mrm::run_due(store, chrono::Utc::now(), force).await;
    for (account, r) in &done {
        match r {
            Ok(s) => debug!(account, ?s, "ManagedFolderAssistant processed a mailbox"),
            Err(e) => warn!(account, error = %e, "ManagedFolderAssistant failed on a mailbox"),
        }
    }
    done.len()
}

/// Runs for the life of the server.
pub async fn run(store: Store) -> crate::Result<()> {
    tokio::time::sleep(STARTUP_DELAY).await;
    loop {
        run_once(&store, false).await;
        tokio::time::sleep(CHECKPOINT).await;
    }
}
