//! The commands of a running A/B system. The booted root is locked
//! (read-only); the other root is unlocked (read-write, mounted at
//! [`OTHER_MOUNT`]). Which is which follows only from which root booted.
//! The boot default is the root that last finished starting.

use anyhow::{Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::boot::Esp;
use crate::error::{classified, destination_cause, refuse, DestinationCause, ErrorClass};
use crate::init_system::{Health, Startup};
use crate::installation::Installation;
use crate::inventory::Inventory;
use crate::other::OTHER_MOUNT;
use crate::other_record::{Guarded, Holds, Writing};
use crate::settings::{Saved, SetAside};
use crate::sync::{SyncReport, Synchronization};
use crate::target::{require_root, Target};
use crate::Slot;

/// The schema of [`Status`].
pub const STATUS_SCHEMA_VERSION: u32 = 12;

/// The running system as an A/B installation.
pub(crate) struct Running {
    pub target: Target,
    pub record: Installation,
    pub esp: Esp,
    pub booted: Slot,
}

impl Running {
    /// The running A/B system. A system without the root marker
    /// (`usr/lib/recab/immutable`) is not A/B, whatever programs it holds.
    pub fn read() -> Result<Self> {
        let target = Target::running()?;
        let marker = Path::new(recinit::installed::IMMUTABLE_CONFIG);
        if crate::filesystem::Root::open(&target.root)?
            .metadata(marker)?
            .is_none()
        {
            return Err(refuse(format!(
                "this is not an A/B system: it has no root marker (/{}), so it has one root and no root A or B. \
                 recab is in the base of every system, but its commands work only on A/B installations. \
                 Here, change /etc directly and update with 'recupdate apply'",
                marker.display()
            )));
        }
        let record = Installation::require(&target)?;
        let esp = Esp::new(&target)?;
        let booted = record.slot_of(&esp.booted_root()?)?;
        Ok(Self {
            target,
            record,
            esp,
            booted,
        })
    }

    pub fn other(&self) -> Slot {
        self.booted.other()
    }

    /// Where the other root is mounted: [`OTHER_MOUNT`] when something is
    /// mounted there that is not the booted root.
    pub fn other_mount(&self) -> Result<Option<PathBuf>> {
        use std::os::unix::fs::MetadataExt;
        let point = Path::new(OTHER_MOUNT);
        let table = self.target.mount_table()?;
        let root = std::fs::metadata(&self.target.root)?.dev();
        Ok(table
            .iter()
            .rev()
            .find(|m| m.mount_point == point)
            .filter(|m| libc::makedev(m.dev.0, m.dev.1) != root)
            .map(|_| point.to_path_buf()))
    }

    /// The booted root as it ships, without this computer's settings or
    /// anything else mounted in it: checked (and bound when missing) now.
    pub fn bare_root(&self) -> Result<PathBuf> {
        crate::booted::bare_root(&self.target)
    }
}

/// `recab status --json`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub schema_version: u32,
    /// The booted root: locked (read-only).
    pub booted: Slot,
    /// The other root: unlocked (read-write); changes go there.
    pub other: Slot,
    /// Where the other root is mounted; `None` when it is not mounted.
    pub other_mount: Option<String>,
    /// The other root has a boot entry whose files are on the ESP, so it
    /// can be started. `false` after a copy that did not finish.
    pub other_bootable: bool,
    /// The root the boot loader starts by default: the one that last
    /// finished starting. `None` when the default names neither root.
    pub boot_default: Option<Slot>,
    /// The root picked for the next boot only, if any.
    pub next_boot_once: Option<Slot>,
    /// This boot's settings in /etc: `shared`, `temporary` or `locked`;
    /// `None` when the boot did not say (an older initramfs).
    pub settings: Option<String>,
    /// Why the settings are locked, or a note on a temporary boot.
    pub settings_reason: Option<String>,
    /// What the last boot that set something aside moved out of the stored
    /// settings.
    pub settings_set_aside: Option<SetAside>,
    /// The settings `recab update` saved, newest first.
    pub settings_saved: Vec<Saved>,
    /// What the next boot does with the stored settings.
    pub settings_requests: Vec<String>,
    /// What the other root holds, as recorded.
    pub other_holds: Option<Holds>,
    /// The release the other root holds, when it holds an update.
    pub other_serial: Option<u64>,
    /// When recab or Recipe last recorded the other root.
    pub other_recorded: Option<String>,
    /// The record says the other root was changed by hand. Status does not
    /// read the other root.
    pub other_changed: bool,
    /// A Recipe write into the other root that began and was not recorded
    /// as finished: still running, or interrupted (status takes no lock, so
    /// it cannot tell which; a writer under the lock can).
    pub other_writing: Option<Writing>,
}

pub fn status() -> Result<Status> {
    let running = Running::read()?;
    let settings = crate::settings::state(&running.target)?;
    let record = crate::other_record::read(&running)?;
    Ok(Status {
        schema_version: STATUS_SCHEMA_VERSION,
        booted: running.booted,
        other: running.other(),
        other_mount: running
            .other_mount()?
            .map(|point| point.display().to_string()),
        other_bootable: running.esp.missing_boot_file(running.other())?.is_none(),
        boot_default: running.esp.default_slot()?,
        next_boot_once: running.esp.one_time_pick()?,
        settings: settings.settings,
        settings_reason: settings.reason,
        settings_set_aside: settings.set_aside,
        settings_saved: settings.saved,
        settings_requests: settings.requests,
        other_holds: record.as_ref().and_then(|r| r.holds),
        other_serial: record.as_ref().and_then(|r| r.serial),
        other_recorded: record.as_ref().map(|r| r.written.clone()),
        other_changed: record.as_ref().is_some_and(|r| r.changed_by_hand),
        other_writing: record.and_then(|r| r.writing),
    })
}

/// What `recab copy` did.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Copied {
    pub from: Slot,
    pub to: Slot,
    /// The other root's filesystem was created anew first.
    pub recreated: bool,
    /// Why it was created anew.
    pub recreated_because: Option<String>,
    /// The other root held the previous system, which is gone now.
    pub overwrote_previous: bool,
    /// Facts about the run: the previous system, the runtime policy.
    pub notes: Vec<String>,
    pub report: SyncReport,
}

/// The flags of `recab copy`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CopyOptions {
    /// Overwrite the other root although it was changed by hand.
    pub discard_changes: bool,
    /// Create the other root's filesystem anew in any case.
    pub fresh: bool,
}

fn say(quiet: bool, text: &str) {
    if !quiet {
        eprintln!("recab: {text}");
    }
}

/// Make the other root a copy of the booted root, and its boot files the
/// booted root's. Works when the other root is stale, damaged or cannot be
/// mounted or read: then its filesystem is created anew and filled.
///
/// First the guard: a root changed by hand since recab or Recipe last wrote
/// it is not overwritten without `--discard-changes`. Then everything is
/// read and checked before anything is written. Then the other root's two
/// boot entries are removed, the copy is made, and the entries are written
/// back as the last step: a copy that did not finish cannot be started. An
/// error about the booted root, or a copy that does not fit even a new
/// filesystem, leaves the other root as it was. At the end the record says
/// the other root holds a copy.
pub fn copy(options: CopyOptions, quiet: bool) -> Result<Copied> {
    require_root("copy")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let guarded = crate::other_record::guard(&running, options.discard_changes)?;
    let copied = copy_locked(&running, &guarded, options.fresh, quiet)?;
    let point = Path::new(OTHER_MOUNT);
    let before = crate::other_record::read(&running)?;
    let record = crate::other_record::record(
        &running,
        before.as_ref(),
        Some(Holds::Copy),
        None,
        Some(crate::other_record::fingerprint(point)?),
        false,
    );
    crate::other_record::write(&running, &record, Some(point)).map_err(|err| {
        classified(
            ErrorClass::PartialUpdate,
            format!(
                "root {} holds the copy and its boot entries, but recording it failed: {err:#}",
                copied.to
            ),
        )
    })?;
    Ok(copied)
}

/// What the read-only look at the other root decided.
enum Plan {
    /// Copy in place.
    InPlace(Synchronization),
    /// Create its filesystem anew first, for this reason.
    Recreate(String),
}

/// [`copy`] after the guard, with the recab lock held by the caller: read
/// and plan, remove both entries, write (creating the filesystem anew when
/// what the other root holds stops the copy, at plan or at write time,
/// once), apply the runtime policy to the other root, write both entries.
/// The record is the caller's.
pub(crate) fn copy_locked(
    running: &Running,
    guarded: &Guarded,
    fresh: bool,
    quiet: bool,
) -> Result<Copied> {
    let (from, to) = (running.booted, running.other());
    let mut notes = Vec::new();
    if guarded.previous {
        let line = format!(
            "root {to} holds the previous system; after this there is no previous system to start"
        );
        eprintln!("recab: {line}");
        notes.push(line);
    }
    let to_uuid = running.record.uuid(to).to_string();
    let from_uuid = running.record.uuid(from).to_string();
    let device = crate::other::device(&to_uuid)?;
    {
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(&device)?.rdev() == std::fs::metadata(&running.target.root)?.dev() {
            return Err(refuse("the other root's partition is the booted root"));
        }
    }
    let point = Path::new(OTHER_MOUNT);
    let mounted = crate::other::mounted(&device)?;
    if let Some((at, _)) = &mounted {
        if at != point {
            return Err(refuse(format!(
                "root {to} is mounted at '{}'; unmount it there",
                at.display()
            )));
        }
    }
    let source = running.bare_root()?;
    crate::other::unlock(&device)?;

    // Read and check, writing nothing. A root this run mounts is mounted
    // read-only until its entries are gone.
    let mounted_here = mounted.is_none() && crate::other::mount(&device, point, false).is_ok();
    let readable = mounted.is_some() || mounted_here;
    let read_only = mounted.as_ref().is_some_and(|(_, ro)| *ro) || mounted_here;
    let checked = (|| -> Result<_> {
        let boundaries = crate::booted::boundaries(readable.then_some(point))?;
        say(
            quiet,
            &format!("reading the booted root {from} at {}", source.display()),
        );
        let desired = Inventory::capture(&source, &boundaries)?;
        let prepared = Synchronization::prepare(
            &source,
            desired,
            boundaries.clone(),
            to,
            &to_uuid,
            &from_uuid,
        )?;
        // Only the other root's own state calls for a new filesystem.
        let plan = if fresh {
            Plan::Recreate("'--fresh' was given".into())
        } else if !readable {
            Plan::Recreate(format!("root {to} cannot be mounted"))
        } else {
            match Synchronization::observe(point, &boundaries) {
                Err(err) => Plan::Recreate(format!("root {to} cannot be read ({err:#})")),
                Ok(observed) => match Synchronization::plan(&prepared, observed) {
                    Ok(sync) => Plan::InPlace(sync),
                    Err(err) => match destination_cause(&err) {
                        Some(DestinationCause::Contents) => Plan::Recreate(format!("{err:#}")),
                        Some(DestinationCause::Space) => {
                            let fit = prepared.fits_new_filesystem(point)?;
                            if !fit.fits {
                                return Err(refuse(format!(
                                    "{err:#}. The booted root needs up to {} bytes and {} inodes, more than even a new filesystem on root {to}'s partition holds ({} bytes, {} inodes), so root {to} was left as it was. \
                                     Remove software from the system (in root {to}, then start it), or give root {to} a larger partition",
                                    fit.bytes, fit.inodes, fit.room_bytes, fit.room_inodes
                                )));
                            }
                            Plan::Recreate(format!(
                                "the copy does not fit into root {to} as it is ({err:#}), but it fits a new filesystem on that partition"
                            ))
                        }
                        None => return Err(err),
                    },
                },
            }
        };
        Ok((prepared, plan))
    })();
    let (prepared, plan) = match checked {
        Ok(checked) => checked,
        Err(err) => {
            if mounted_here {
                let _ = crate::other::unmount(point);
            }
            return Err(err);
        }
    };

    crate::other_record::begin_overwrite(running)?;
    running.esp.remove_entry(to)?;
    let recreate = |reason: &str| -> Result<Synchronization> {
        say(
            quiet,
            &format!("creating root {to}'s filesystem anew: {reason}"),
        );
        if crate::other::mounted(&device)?.is_some() {
            crate::other::unmount(point)?;
        }
        crate::other::make_filesystem(&device)?;
        crate::other::mount(&device, point, true)?;
        let observed = Synchronization::observe(point, prepared.boundaries())?;
        Synchronization::plan(&prepared, observed)
    };
    let (sync, mut recreated_because) = match plan {
        Plan::InPlace(sync) => {
            if read_only {
                crate::other::remount_writable(point)?;
            }
            (sync, None)
        }
        Plan::Recreate(reason) => (recreate(&reason)?, Some(reason)),
    };
    say(
        quiet,
        &format!("copying root {from} to root {to} at {OTHER_MOUNT}"),
    );
    let report = match sync.apply() {
        Ok(report) => {
            sync.verify(point)?;
            report
        }
        Err(err)
            if recreated_because.is_none()
                && destination_cause(&err) == Some(DestinationCause::Contents) =>
        {
            drop(sync);
            let reason =
                format!("{err:#}; root {to} is half-written, so it is made anew and copied again");
            let again = recreate(&reason)?;
            let report = again.apply()?;
            again.verify(point)?;
            recreated_because = Some(reason);
            report
        }
        Err(err) => return Err(err),
    };
    for note in crate::runtime::apply_to_other(point) {
        say(quiet, &note);
        notes.push(note);
    }
    say(quiet, &format!("writing root {to}'s boot files on the ESP"));
    running.esp.copy_slot(from, to, &to_uuid).map_err(|err| {
        classified(
            ErrorClass::PartialUpdate,
            format!("root {to} holds the copy, but its boot entries could not be written; run 'recab copy' again: {err:#}"),
        )
    })?;
    running.esp.require_bootable(to)?;
    if let Some(reason) = &recreated_because {
        notes.push(format!("root {to}'s filesystem was created anew: {reason}"));
    }
    Ok(Copied {
        from,
        to,
        recreated: recreated_because.is_some(),
        recreated_because,
        overwrote_previous: guarded.previous,
        notes,
        report,
    })
}

/// Pick the other root for the next boot only (`cancel`: clear the pick).
/// Returns the other root.
pub fn boot_other(cancel: bool) -> Result<Slot> {
    require_root("boot-other")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let other = running.other();
    if cancel {
        running.esp.set_one_time_pick(None)?;
        return Ok(other);
    }
    pick_other(&running)
}

/// Pick the other root for the next boot only, with the recab lock already
/// held by the caller. Refuses when its entry or a file it loads is missing.
pub(crate) fn pick_other(running: &Running) -> Result<Slot> {
    let other = running.other();
    if running.esp.entry(Some(other))?.is_none() {
        return Err(refuse(format!(
            "root {other} has no boot entry because a copy into it did not finish; run 'recab copy' to finish it"
        )));
    }
    if let Some(missing) = running.esp.missing_boot_file(other)? {
        return Err(refuse(format!(
            "root {other}'s entry loads '{missing}', which is missing; run 'recab copy' to give it the booted root's boot files"
        )));
    }
    running.esp.set_one_time_pick(Some(other))?;
    Ok(other)
}

/// What `recab started` found and did.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Started {
    pub booted: Slot,
    pub health: Health,
    /// The booted root became the boot default.
    pub made_default: bool,
    /// Startup did not finish on a root that is not the boot default, so
    /// the machine is restarting into the default.
    pub restarting: bool,
    /// This boot uses the shipped settings (`recab.settings=temporary`): a
    /// recovery boot. `started` only reported; it changed nothing.
    pub recovery: bool,
}

/// Run once per boot after startup: wait (at most `timeout`) for startup to
/// finish.
/// - Finished (with or without a failed service): when the booted root is
///   not the boot default, make it the default.
/// - Ended in the init's emergency state or did not finish in time: when the
///   booted root is not the boot default, restart, so the default starts.
///   When it is the default, change nothing: there is nothing to go back to.
/// - Otherwise (shutting down) change nothing.
///
/// A boot from a shipped-settings entry (`recab.settings=temporary` on the
/// kernel command line) is a recovery boot: it only reports how startup
/// ended. It does not change the boot default, record the previous system,
/// write or remove boot entries, prune the set-aside settings or restart.
pub fn started(timeout: Duration) -> Result<Started> {
    require_root("started")?;
    let running = Running::read()?;
    let health = crate::init_system::health(&running.target, timeout)?;
    let mut made_default = false;
    let mut restarting = false;
    if recovery_boot(&running.target)? {
        return Ok(Started {
            booted: running.booted,
            health,
            made_default,
            restarting,
            recovery: true,
        });
    }
    let _lock = running.target.lock()?;
    match running.esp.reconcile_entries(running.booted) {
        Ok(done) => {
            for line in done {
                eprintln!("recab: {line}");
            }
        }
        Err(err) => eprintln!(
            "recab: warning: the boot entries could not be put in order ({err:#}); 'recab copy' writes the other root's again"
        ),
    }
    match crate::settings::prune_set_aside(&running.target) {
        Ok(removed) => {
            for path in removed {
                eprintln!(
                    "recab: removed the older set-aside settings {}",
                    path.display()
                );
            }
        }
        Err(err) => {
            eprintln!("recab: warning: older set-aside settings could not be removed: {err:#}")
        }
    }
    match health.startup {
        Startup::Running | Startup::Failed => {
            if running.esp.default_slot()? != Some(running.booted) {
                running.esp.set_default(running.booted)?;
                made_default = true;
                if let Err(err) = record_previous(&running) {
                    eprintln!(
                        "recab: warning: root {} is the previous system now, but recording that failed: {err:#}",
                        running.other()
                    );
                }
            }
        }
        Startup::Emergency | Startup::TimedOut => {
            if running.esp.default_slot()? != Some(running.booted) {
                eprintln!(
                    "recab: root {} {}; it is not the boot default, so the machine restarts into the default",
                    running.booted,
                    health.describe(timeout)
                );
                crate::init_system::reboot(running.target.init()?)?;
                restarting = true;
            }
        }
        Startup::Inconclusive => {}
    }
    Ok(Started {
        booted: running.booted,
        health,
        made_default,
        restarting,
        recovery: false,
    })
}

/// This boot started from a shipped-settings entry: its kernel command line
/// holds [`recinit::installed::SETTINGS_TEMPORARY_OPTION`].
fn recovery_boot(target: &Target) -> Result<bool> {
    let path = target.cmdline_path();
    let cmdline =
        std::fs::read_to_string(&path).with_context(|| format!("reading '{}'", path.display()))?;
    Ok(cmdline
        .split_whitespace()
        .any(|word| word == recinit::installed::SETTINGS_TEMPORARY_OPTION))
}

/// The booted root became the default: the other root holds the system
/// that ran before. Recorded with its fingerprint when it is mounted.
fn record_previous(running: &Running) -> Result<()> {
    let point = running.other_mount()?;
    let fingerprint = point
        .as_deref()
        .map(crate::other_record::fingerprint)
        .transpose()?;
    let before = crate::other_record::read(running)?;
    let record = crate::other_record::record(
        running,
        before.as_ref(),
        Some(Holds::Previous),
        None,
        fingerprint,
        false,
    );
    crate::other_record::write(running, &record, point.as_deref())
}
