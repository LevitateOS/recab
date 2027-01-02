//! Built-in, idempotent on-disk layout migrations.
//!
//! Every transition detects its need directly from the disk; there is no
//! separate applied-migrations state file that can drift when roots swap or an
//! older root boots. Adding a new release-crossing transition means adding one
//! row to [`MIGRATIONS`], and retiring it means deleting that row once the
//! source version is no longer supported.
//!
//! Read-only record compatibility that does not write to disk stays beside its
//! parser:
//! - `other_record.rs`: pre-0.4.0 `written` records (no `recorded` field) and
//!   pre-0.5.0 `overwriting` records (no `overwriter` process metadata). Retire
//!   when no system older than recab 0.5.0 can cross into a current release.

use anyhow::Result;
use std::path::Path;

use crate::ab::Running;
use crate::filesystem::Root;

/// Where a migration runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Runs on the unlocked other root during `copy` / `update` (idempotent
    /// because an older root can always be copied or restored).
    OtherRoot,
    /// Runs once on the running machine after a good boot (`started`).
    Machine,
}

/// One built-in migration.
#[allow(dead_code)]
pub(crate) struct Migration {
    pub id: &'static str,
    pub from_version: &'static str,
    pub scope: Scope,
    pub summary: &'static str,
}

/// Registry of active on-disk layout migrations.
pub(crate) const MIGRATIONS: &[Migration] = &[
    Migration {
        id: "esp-private-umask",
        from_version: "1.0",
        scope: Scope::OtherRoot,
        summary: "Rewrite recfstab 1.0 ESP options (fmask=0022,dmask=0022) to umask=0077 in the copied root's fstab",
    },
    Migration {
        id: "retired-runtime-policy",
        from_version: "1.0",
        scope: Scope::OtherRoot,
        summary: "Remove retired immutable-root drop-ins (systemd-sysusers, sshd-keygen@) and OpenRC hwclock block when unchanged",
    },
    Migration {
        id: "seed-initial-base",
        from_version: "0.4.0",
        scope: Scope::Machine,
        summary: "Seed base.json after an update made by a recab before 0.4.0 once the updated root becomes the boot default",
    },
];

/// Drop-ins recab wrote earlier, removed when their text is [`crate::runtime::DROPIN`]:
/// these units write machine state, which `/etc` now holds.
pub(crate) const RETIRED_DROPINS: &[&str] = &["systemd-sysusers.service", "sshd-keygen@.service"];

/// The block recab appended to OpenRC's `conf.d/hwclock` earlier, cut out
/// again; the clock's drift file is a setting now.
pub(crate) const RETIRED_CLOCK: &str = "# recab immutable clock\nclock_adjfile=\"NO\"\n";
pub(crate) const RETIRED_CLOCK_MARK: &str = "# recab immutable clock";

/// One retired-policy cleanup action to apply to a root.
pub(crate) enum RetiredAction {
    /// Remove this file, and its parent folder if empty afterwards.
    RemoveFile,
    /// Rewrite this file with the given text.
    Rewrite(String),
}

pub(crate) struct RetiredChange {
    pub path: String,
    pub action: RetiredAction,
}

/// Inspect `opened` for retired runtime policy files (`retired-runtime-policy`).
pub(crate) fn check_retired_runtime_policy(
    opened: &Root,
    dropin_text: &str,
    hwclock_path: &str,
) -> Result<(Vec<RetiredChange>, Vec<String>)> {
    let mut changes = Vec::new();
    let mut notes = Vec::new();
    for unit in RETIRED_DROPINS {
        let p = format!("etc/systemd/system/{unit}.d/90-recab-immutable.conf");
        match opened.file_type(Path::new(&p)) {
            Ok(Some(libc::S_IFREG)) => {
                if opened.optional_text(Path::new(&p))?.as_deref() == Some(dropin_text) {
                    changes.push(RetiredChange {
                        path: p,
                        action: RetiredAction::RemoveFile,
                    });
                } else {
                    notes.push(format!(
                        "/{p} is not the text recab wrote, so it was left as it is; recab no longer skips {unit} on a locked root. Remove the file if you did not make it."
                    ));
                }
            }
            Ok(Some(_)) => notes.push(format!(
                "/{p} is not a regular file, so it was left as it is; recab no longer skips {unit} on a locked root."
            )),
            Ok(None) => {}
            // A folder on the way is not a folder: nothing recab wrote.
            Err(_) => {}
        }
    }
    if let Some(text) = opened.optional_text(Path::new(hwclock_path))? {
        if text.contains(RETIRED_CLOCK_MARK) {
            if text.contains(RETIRED_CLOCK) {
                changes.push(RetiredChange {
                    path: hwclock_path.into(),
                    action: RetiredAction::Rewrite(text.replacen(RETIRED_CLOCK, "", 1)),
                });
            } else {
                notes.push(format!(
                    "/{hwclock_path} holds a changed '{RETIRED_CLOCK_MARK}' block, so it was left as it is; recab no longer turns the clock's drift file off. Remove the block if you did not make it."
                ));
            }
        }
    }
    Ok((changes, notes))
}

/// Apply `OtherRoot`-scoped migrations to the other root at `root`.
/// (`esp-private-umask` is performed inline during `fstab::for_slot`;
/// `retired-runtime-policy` is applied through `runtime::Policy`.)
pub(crate) fn apply_to_other_root(root: &Path) -> Vec<String> {
    let mut notes = crate::runtime::apply_to_other(root);
    let _ = MIGRATIONS; // keep registry referenced in release builds
    notes.retain(|n| !n.is_empty());
    notes
}

/// Run `Machine`-scoped migrations after a good boot (`recab started`).
pub(crate) fn run_machine(running: &Running) -> Result<()> {
    crate::changes::settle(running)
}
