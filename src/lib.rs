//! recab manages the two root filesystems of an A/B installation, A and B.
//!
//! - The booted root is locked: mounted read-only, its block device
//!   read-only.
//! - The other root is unlocked: its block device writable, mounted
//!   read-write at [`OTHER_MOUNT`]. Changes are made there.
//! - Which is which follows only from which root booted.
//! - `copy` makes the other root a copy of the booted root and keeps what the
//!   other root has of its own.
//! - `changes` says what each root has of its own since the last copy.
//! - `update` installs a release into the other root and picks it for the
//!   next boot.
//! - The boot loader's default is the root that last finished starting;
//!   starting the other root is a one-time pick (`boot-other`), and
//!   `started` makes a root the default once it finished starting.
//!
//! - `/etc` is this computer's settings, shared by both roots: an overlay
//!   whose upper is on the shared `/var`. recab reads the booted root as it
//!   ships at `/run/recab/booted`, never at `/`.
//!
//! The initramfs (recinit's installed template) does the locking and mounts
//! the settings at boot.

mod ab;
mod base;
mod boot;
mod booted;
mod changes;
mod compare;
#[cfg(feature = "contracts")]
pub mod contract;
mod copy;
mod entry;
mod enter;
mod error;
mod filesystem;
mod fstab;
mod immutable;
mod init;
mod init_system;
mod installation;
mod inventory;
mod luks;
mod migrate;
mod other;
mod other_record;
mod package;
mod passphrase;
mod process;
mod proven;
mod receipt;
mod runtime;
mod settings;
mod slot_b;
mod states;
pub mod stop;
mod sync;
mod target;
mod time;
mod update;
mod version;
mod written;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

pub use ab::{
    boot_other, keep, started, status, BootOther, Kept, Started, Status, STATUS_SCHEMA_VERSION,
};
pub use changes::{
    changes, Change, ChangeAction, ChangeKind, Changes, ChangesAnswer, Relation, Unfinished,
    CHANGES_SCHEMA_VERSION,
};
pub use compare::{
    compare, compare_roots, ComparedSystem, Comparison, Difference, DifferenceKind, FolderSize,
    NotRead, Same, COMPARISON_SCHEMA_VERSION,
};
pub use copy::{
    copy, copy_loss, merge, merge_plan, Clash, ClashSide, Copied, CopyItem, CopyLoss, CopyOptions,
    CopyPlan, ExactCopy, Fate,
    COPY_SCHEMA_VERSION,
};
pub use distro_profile::InitSystem;
pub use enter::{enter, EnterOptions};
pub use entry::{entry_name, layout_name, shipped_entry_name, ENTRIES_DIR};
pub use error::{error_text, stable_exit_code, stopped_loss, stopped_plan, ErrorClass, ErrorPayload};
pub use init::{InitLayout, InitRequest};
pub use init_system::{Health, Startup, STARTUP_TIMEOUT_SECS};
pub use installation::{installation_file, verify as verify_installation, VerifiedInstallation};
pub use luks::DISK_KEY_REL;
pub use other::OTHER_MOUNT;
pub use other_record::{
    other_check, other_written, Holds, NewRelease, OtherRecorded, OtherWrite, WriteKind, Writing,
};
pub use package::{started_service_link, RECAB_BIN};
pub use passphrase::passphrase;
pub use settings::{
    reset as settings_reset, restore as settings_restore, save as settings_save, settings_hidden,
    HiddenKind, HiddenRoot, HiddenSetting, SavePoint, Saved, SetAside, SettingsHidden,
    SettingsRequests, SettingsSaved, SETTINGS_HIDDEN_SCHEMA_VERSION,
};
pub use sync::SyncReport;
pub use proven::{DidNotStart, OtherHealth};
pub use states::{BootedState, OtherState};
pub use update::{update, Reporter, UpdateLine, UpdateOptions, Updated};

/// Root identifier (A/B). Its one spelling (`A`, `B`) is used by the CLI
/// and the JSON.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub const ALL: [Slot; 2] = [Slot::A, Slot::B];

    pub fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }
}

impl std::fmt::Display for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Slot::A => "A",
            Slot::B => "B",
        })
    }
}

impl std::str::FromStr for Slot {
    type Err = String;

    /// `A` or `B`, in either case; nothing else.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Slot::ALL
            .into_iter()
            .find(|slot| slot.to_string().eq_ignore_ascii_case(text))
            .ok_or_else(|| format!("'{text}' is not a root (A or B)"))
    }
}

/// One `--machine-events` line on stderr: a command started, finished or
/// failed.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub schema_version: u32,
    /// `started`, `finished` or `failed`.
    pub event: String,
    pub operation: String,
    pub message: String,
    /// The exit status, once the command ended.
    pub code: Option<u8>,
    /// On `failed`, with clashes in the way of a merge: what `recab merge
    /// --dry-run --json` prints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<CopyPlan>,
    /// On `failed`, when a copy erases something and nobody said yes: what
    /// `recab copy --dry-run --json` prints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loss: Option<CopyLoss>,
}

/// Set up a freshly installed system: for A/B, root B becomes a copy of
/// root A, the boot entries are written and A is the default; for a
/// mutable install, its one entry.
pub fn init(request: &InitRequest) -> Result<()> {
    target::require_root("init")?;
    let target = target::Target::installed(&request.root)?;
    let _lock = target.lock()?;
    init::run(target, request)
}

/// How startup of the running system ended, waiting at most `timeout` for
/// it to finish. Only reads; needs no A/B layout.
pub fn health(timeout: Duration) -> Result<Health> {
    init_system::health(&target::Target::running()?, timeout)
}

/// Write recab's package contents for `init` into the tree `root` (what
/// Recipe packages): the enabled `recab-started` service and the
/// read-only root's runtime policy.
pub fn install_unit(root: &Path, init: InitSystem, bin: &str) -> Result<()> {
    package::write(root, init, bin)
}
