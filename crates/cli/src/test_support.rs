//! Shared by tests, across modules, that fork a subprocess.
//!
//! Linux denies writing to a file that's being executed, and denies executing a file that's open
//! for writing, both by inode, regardless of path or which thread opened it. `fork` copies a
//! thread's whole file descriptor table, so if one test's script is mid-write when an unrelated
//! test forks for its own, unrelated exec, the forked child carries a duplicate of that write
//! descriptor until its own exec closes it, and the writer's later attempt to exec its own script
//! can race against that and fail with ETXTBSY. `FORK` makes every such write and every such fork
//! across the test binary mutually exclusive, so the two can never overlap.

#![cfg(test)]

use std::sync::Mutex;

pub(crate) static FORK: Mutex<()> = Mutex::new(());

/// l8s's pinned Helm, in the user's own l8s cache, fetched there once, for tests that run real Helm.
pub(crate) fn helm() -> std::path::PathBuf {
    static FETCHED: Mutex<()> = Mutex::new(());
    let _once = FETCHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = crate::cluster::helm::helm_path(&crate::config::Dirs::of_user().unwrap().cache);
    crate::cluster::helm::fetch_helm(&path).unwrap();
    path
}
