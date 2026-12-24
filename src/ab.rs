//! The commands of a running A/B system. The booted root is locked
//! (read-only); the other root is unlocked (read-write, mounted at
//! [`OTHER_MOUNT`]). Which is which follows only from which root booted.
//! The boot default is the root that last finished starting.

use anyhow::{Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::boot::Esp;
use crate::error::{
    classified, destination_cause, error_class, or_class, refuse, DestinationCause, ErrorClass,
};
use crate::init_system::{Health, Startup};
use crate::installation::Installation;
use crate::inventory::Inventory;
use crate::other::OTHER_MOUNT;
use crate::changes::{Change, Relation, Unfinished};
use crate::copy_when::CopyWhen;
use crate::guard::Guarded;
use crate::other_record::{Holds, Overwrite, Writing};
use crate::settings::{SavePoint, Saved, SetAside};
use crate::sync::{SyncReport, Synchronization};
use crate::target::{require_root, Target};
use crate::written::Mark;
use crate::Slot;

/// The schema of [`Status`].
pub const STATUS_SCHEMA_VERSION: u32 = 13;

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
    /// The save points of `recab settings save`, newest first.
    pub settings_save_points: Vec<SavePoint>,
    /// What the next boot does with the stored settings.
    pub settings_requests: Vec<String>,
    /// Which root has changes the other lacks, since the last copy.
    pub relation: Relation,
    /// The changes each root has of its own: programs and releases, and what
    /// the last `recab changes` of this boot found changed by hand.
    pub changes: Vec<Change>,
    /// `changes` names every change made by hand: both roots were read this
    /// boot, and nothing at all was written to the other root since (the
    /// booted one is locked). `false` after any write into it, by hand, by
    /// Recipe or by any program, one that is still only in memory included,
    /// and when that cannot be told. Then files changed by hand since the
    /// last check are not in `changes`; `recab changes` looks.
    pub by_hand_checked: bool,
    /// Why the relation cannot be told or the other root is not whole, with
    /// the way forward.
    pub relation_note: Option<String>,
    /// What did not finish in the other root; `relation_note` says how to go
    /// on. Status takes no lock, so it may also still be running.
    pub unfinished: Option<Unfinished>,
    /// When the other root is made a copy again without being asked.
    pub copy_when: CopyWhen,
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
    /// The booted root is the boot default. While it is not and the other
    /// root can be started, nothing writes the other root ('recab keep').
    pub booted_is_default: bool,
    /// This boot's startup verdict, from `/run/recab/started.json`:
    /// `starting`, `default`, `made_default`, `held_back`, `restarting`,
    /// `inconclusive`, or `unknown` when `recab started` left none.
    pub startup: String,
    /// What failed at this start that did not fail at the last good start
    /// of the default root (a held-back start names them here).
    pub new_failures: Vec<String>,
    /// The other root's checks of this boot: `None` when none ran this boot
    /// or a write into it began since. Status never runs them itself.
    pub other_healthy: Option<bool>,
    /// Why the other root should not be started, with the way forward.
    pub other_problems: Vec<String>,
    /// Facts about the other root that do not stop it.
    pub other_notes: Vec<String>,
    /// Disk encryption: `luks2` when the booted root is a LUKS container,
    /// else `none`.
    pub encryption: String,
}

pub fn status() -> Result<Status> {
    status_of(&Running::read()?)
}

pub(crate) fn status_of(running: &Running) -> Result<Status> {
    let settings = crate::settings::state(&running.target)?;
    let record = crate::other_record::read(running)?;
    let state = crate::proven::started_state(running);
    let health = crate::proven::cached_health(running);
    let quick = crate::changes::quick(running, record.as_ref())?;
    let copy_when = crate::copy_when::when(running, record.as_ref(), quick.relation)?;
    let boot_default = running.esp.default_slot()?;
    let encryption = match crate::other::device(running.record.uuid(running.booted))
        .ok()
        .map(|d| crate::luks::is_luks(&d))
    {
        Some(Ok(true)) => "luks2",
        _ => "none",
    }
    .to_string();
    Ok(Status {
        schema_version: STATUS_SCHEMA_VERSION,
        booted: running.booted,
        other: running.other(),
        other_mount: running
            .other_mount()?
            .map(|point| point.display().to_string()),
        other_bootable: running.esp.missing_boot_file(running.other())?.is_none(),
        boot_default,
        next_boot_once: running.esp.one_time_pick()?,
        settings: settings.settings,
        settings_reason: settings.reason,
        settings_set_aside: settings.set_aside,
        settings_saved: settings.saved,
        settings_save_points: settings.save_points,
        settings_requests: settings.requests,
        relation: quick.relation,
        changes: quick.changes,
        by_hand_checked: quick.by_hand_checked,
        relation_note: quick.note,
        unfinished: quick.unfinished,
        copy_when,
        other_holds: record.as_ref().and_then(|r| r.holds),
        other_serial: record.as_ref().and_then(|r| r.serial),
        other_recorded: record.as_ref().map(|r| r.written.clone()),
        other_changed: record.as_ref().is_some_and(|r| r.changed_by_hand),
        other_writing: record.and_then(|r| r.writing),
        booted_is_default: boot_default == Some(running.booted),
        startup: state
            .as_ref()
            .map_or_else(|| "unknown".to_string(), |s| s.verdict.clone()),
        new_failures: state.map(|s| s.new_failures).unwrap_or_default(),
        other_healthy: health.as_ref().map(|h| h.healthy),
        other_problems: health
            .as_ref()
            .map(|h| h.problems.clone())
            .unwrap_or_default(),
        other_notes: health.map(|h| h.notes).unwrap_or_default(),
        encryption,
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
    /// Overwrite the other root although it has changes of its own.
    pub discard_changes: bool,
    /// Create the other root's filesystem anew in any case.
    pub fresh: bool,
}

fn say(quiet: bool, text: &str) {
    crate::stop::say(quiet, text);
}

/// Make the other root a copy of the booted root, and its boot files the
/// booted root's. Works when the other root is stale, damaged or cannot be
/// mounted or read: then its filesystem is created anew and filled. A
/// filesystem that is not this installation's ext4 is never reformatted
/// without `--fresh`.
///
/// First the guard: a root with changes the booted one lacks, or that cannot
/// be compared, is not overwritten without `--discard-changes`. Then everything is
/// read and checked before anything is written. Then the other root's boot
/// entries are removed, the copy is made, and the entries are written
/// back as the last step: a copy that did not finish cannot be started. An
/// error about the booted root, or a copy that does not fit even a new
/// filesystem, leaves the other root as it was. The finished copy is the new
/// base ([`crate::base`]), and at the end the record says the other root
/// holds a copy. `events`: tell the steps on stderr.
pub fn copy(options: CopyOptions, quiet: bool, events: bool) -> Result<Copied> {
    require_root("copy")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    crate::proven::require_proven(&running)?;
    if events {
        crate::stop::plan(&[
            ("check", "Look at both roots"),
            ("copy", "Copy the booted root"),
            ("boot", "Make the copy ready to start"),
        ]);
        crate::stop::step("check", "running");
    }
    let guarded = crate::guard::copy(&running, options.discard_changes)?;
    let run = CopyRun {
        fresh: options.fresh,
        quiet,
        events,
        discard: options.discard_changes,
        combine: false,
    };
    if events {
        crate::stop::step("check", "done");
    }
    let (copied, _) = copy_recorded(&running, &guarded, run)?;
    if events {
        crate::stop::done();
    }
    Ok(copied)
}

/// How [`copy_locked`] runs.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CopyRun {
    /// Create the other root's filesystem anew in any case.
    pub fresh: bool,
    pub quiet: bool,
    /// Tell the step `copy` on stderr (and [`copy_recorded`] `boot`).
    pub events: bool,
    /// The other root's own changes are dropped on purpose.
    pub discard: bool,
    /// For `combine`, which has saved them.
    pub combine: bool,
}

/// The other root right after a copy.
pub(crate) enum Fresh {
    /// Nobody else wrote into it. The mark is of when the base was read.
    Same(Option<Mark>),
    /// Somebody changed files in it meanwhile. The base has them as they were
    /// copied, so a check lists them.
    Changed,
}

/// [`copy_locked`], then the boot entries and the record.
pub(crate) fn copy_recorded(
    running: &Running,
    guarded: &Guarded,
    run: CopyRun,
) -> Result<(Copied, Fresh)> {
    let (copied, fresh) = copy_locked(running, guarded, run)?;
    if run.events {
        crate::stop::step("boot", "running");
    }
    let (from, to) = (copied.from, copied.to);
    say(run.quiet, &format!("writing root {to}'s boot files on the ESP"));
    running
        .esp
        .copy_slot(from, to, running.record.uuid(to))
        .and_then(|()| running.esp.require_bootable(to))
        .map_err(|err| {
            classified(
                ErrorClass::PartialUpdate,
                format!("root {to} holds the copy, but its boot entries could not be written; run 'recab copy' again: {err:#}"),
            )
        })?;
    crate::other_record::record_written(running, Holds::Copy, None).map_err(|err| {
        classified(
            ErrorClass::PartialUpdate,
            format!(
                "root {} holds the copy and its boot entries, but recording it failed: {err:#}",
                copied.to
            ),
        )
    })?;
    // Changed: nothing is kept, so status does not say it was checked.
    if let Fresh::Same(mark) = &fresh {
        crate::changes::keep_same(running, mark.clone())?;
    }
    if run.events {
        crate::stop::step("boot", "done");
    }
    Ok((copied, fresh))
}

pub(crate) fn changed_meanwhile(to: Slot) -> String {
    format!("files in root {to} were changed while it was copied; they were left as they are, and 'recab changes' lists them")
}

/// What the read-only look at the other root decided.
#[allow(clippy::large_enum_variant)]
enum Plan {
    /// Copy in place.
    InPlace(Synchronization),
    /// Create its filesystem anew first, for this reason.
    Recreate(String),
}

/// [`copy`] after the guard, with the recab lock held by the caller: read
/// and plan, refuse a foreign filesystem without `--fresh`, check the ESP
/// has room for the boot files, remove the entries, write (creating the
/// filesystem anew when what the other root holds stops the copy, at plan
/// or at write time, once), apply the runtime policy to the other root and
/// write the base. The entries and the record are the caller's. Also returns
/// whether somebody else wrote into the other root meanwhile.
pub(crate) fn copy_locked(
    running: &Running,
    guarded: &Guarded,
    run: CopyRun,
) -> Result<(Copied, Fresh)> {
    crate::proven::require_proven(running)?;
    let CopyRun { fresh, quiet, .. } = run;
    if run.events {
        crate::stop::step("copy", "running");
    }
    let (from, to) = (running.booted, running.other());
    let mut notes = Vec::new();
    if guarded.previous {
        let line = format!(
            "root {to} holds the previous system; after this there is no previous system to start"
        );
        crate::stop::emit(&format!("recab: {line}"));
        notes.push(line);
    }
    let to_uuid = running.record.uuid(to).to_string();
    let from_uuid = running.record.uuid(from).to_string();
    let device = crate::other::device(&to_uuid)?;
    // The filesystem device: the open mapping of an encrypted other root
    // (opened here with this root's disk key), else the partition itself.
    let fsdev = crate::luks::open_other(&device, &format!("root {to}"))?;
    {
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(&fsdev)?.rdev() == std::fs::metadata(&running.target.root)?.dev() {
            return Err(refuse("the other root's partition is the booted root"));
        }
    }
    let point = Path::new(OTHER_MOUNT);
    let mounted = crate::other::mounted(&fsdev)?;
    if let Some((at, _)) = &mounted {
        if at != point {
            return Err(refuse(format!(
                "root {to} is mounted at '{}'; unmount it there",
                at.display()
            )));
        }
    }
    let source = running.bare_root()?;
    crate::other::unlock(&fsdev)?;

    // Read and check, writing nothing. A root this run mounts is mounted
    // read-only until its entries are gone.
    // `--fresh` needs nothing from it, so there any failed mount is only "not
    // mounted".
    let mounted_here = mounted.is_none()
        && match crate::other::mount_to_read(&fsdev, point) {
            Ok(done) => done,
            Err(_) if fresh => false,
            Err(err) => {
                return Err(or_class(err, ErrorClass::StateOrDetection).context(format!(
                    "root {to} could not be mounted to read it, so it was left as it was; run the command again, or pass --fresh to create its filesystem anew"
                )))
            }
        };
    let readable = mounted.is_some() || mounted_here;
    let read_only = mounted.as_ref().is_some_and(|(_, ro)| *ro) || mounted_here;
    let checked = (|| -> Result<_> {
        let boundaries = crate::booted::boundaries(readable.then_some(point))?;
        say(
            quiet,
            &format!("reading the booted root {from} at {}", source.display()),
        );
        let desired = Inventory::capture(&source, &boundaries)?;
        // As the booted root has it; the copy gets its own slot files.
        let booted_files = desired.clone();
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
                // Its filesystem is damaged, or it holds something no copy
                // can be made over.
                Err(err)
                    if crate::filesystem::damaged(&err) || destination_cause(&err).is_some() =>
                {
                    Plan::Recreate(format!("root {to} cannot be read ({err:#})"))
                }
                Err(err) if error_class(&err) == Some(ErrorClass::Stopped) => return Err(err),
                // A file that changed while it was read, or a failure of
                // this run, does not say the filesystem is damaged.
                Err(err) => {
                    return Err(or_class(err, ErrorClass::StateOrDetection).context(format!(
                        "root {to} could not be read, so it was left as it was; run the command again, or pass --fresh to create its filesystem anew"
                    )))
                }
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
        // A filesystem that is not this installation's ext4 may be someone's
        // files (reformatting in place keeps the PARTUUID): refuse before
        // anything is removed or written, unless `--fresh` names the erase.
        // An unreadable blkid and an ext4 pass, here and below. The check reads
        // the filesystem device (`fsdev`): on an encrypted root B that is the
        // open mapping, whose ext4 shows through the LUKS header the partition
        // itself reports as `crypto_LUKS`.
        if matches!(plan, Plan::Recreate(_)) && !fresh {
            crate::other::require_fresh_or_ext4(&fsdev, to)?;
        }
        // A root mounted where recab does not see it is in use: mkfs would
        // refuse it, but only after its entries are gone. recab's own mount
        // holds the device too, so then there is nothing to ask.
        if matches!(plan, Plan::Recreate(_)) && !readable {
            crate::other::require_not_in_use(&fsdev, to)?;
        }
        // The ESP must hold the boot files before the entries go: refuse before
        // anything is removed or written.
        running
            .esp
            .require_esp_room(running.esp.boot_file_sizes(from)?)?;
        // The last moment a stop leaves everything as it was: the overwrite
        // begins right after this.
        crate::stop::check()?;
        Ok((prepared, plan, booted_files))
    })();
    let (prepared, plan, booted_files) = match checked {
        Ok(checked) => checked,
        Err(err) => {
            if mounted_here {
                let _ = crate::other::unmount(point);
            }
            return Err(err);
        }
    };

    crate::proven::forget_health();
    let why = crate::other_record::begin_overwrite(
        running,
        match run {
            CopyRun { combine: true, .. } => Overwrite::Combine,
            CopyRun { discard: true, .. } => Overwrite::Discard,
            _ => Overwrite::Copy,
        },
    )?;
    running.esp.remove_entry(to)?;
    // From here root `to` has no boot entry: any failure leaves it
    // half-written and unbootable, with the booted root untouched.
    let written = (|| -> Result<(SyncReport, Option<String>, Fresh)> {
        let recreate = |reason: &str| -> Result<Synchronization> {
            say(
                quiet,
                &format!("creating root {to}'s filesystem anew: {reason}"),
            );
            if crate::other::mounted(&fsdev)?.is_some() {
                crate::other::unmount(point)?;
            }
            crate::other::make_filesystem(&fsdev)?;
            crate::other::mount(&fsdev, point)?;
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
        let (report, copy) = match sync.apply() {
            Ok(report) => (report, sync.verify(point)?),
            Err(err)
                if recreated_because.is_none()
                    && destination_cause(&err) == Some(DestinationCause::Contents) =>
            {
                drop(sync);
                let reason =
                    format!("{err:#}; root {to} is half-written, so it is made anew and copied again");
                let again = recreate(&reason)?;
                let report = again.apply()?;
                let copy = again.verify(point)?;
                recreated_because = Some(reason);
                (report, copy)
            }
            Err(err) => return Err(err),
        };
        for note in crate::runtime::apply_to_other(point) {
            say(quiet, &note);
            notes.push(note);
        }
        crate::filesystem::flush(&crate::filesystem::Root::open(point)?)?;
        let mark = Mark::take(point);
        let now = Inventory::capture_with_known(
            point,
            prepared.boundaries(),
            Some(&copy.known()),
        )?;
        let clock = crate::runtime::clock_without_block(&source)?;
        let (to_files, changed) = crate::changes::as_copied(copy, now, clock.as_deref());
        crate::base::write(
            &running.target.state_dir,
            crate::base::Copy {
                source: &source,
                from,
                from_files: booted_files,
                to_files,
                discarded: why == Overwrite::Discard,
            },
        )?;
        let fresh = match changed {
            true => Fresh::Changed,
            false => Fresh::Same(mark),
        };
        Ok((report, recreated_because, fresh))
    })();
    let (report, recreated_because, fresh) = written.map_err(|err| {
        // A stop asked mid-copy is not a half-written root to describe: the
        // `stopped` class travels on, and the front end says "Stopped".
        if error_class(&err) == Some(ErrorClass::PartialUpdate)
            || error_class(&err) == Some(ErrorClass::Stopped)
        {
            return err;
        }
        classified(
            ErrorClass::PartialUpdate,
            format!(
                "root {to} is half-written and has no boot entry, so it cannot be started; nothing on the booted root, its entry or the boot default changed; run 'recab copy' again: {err:#}"
            ),
        )
    })?;
    if let Some(reason) = &recreated_because {
        notes.push(format!("root {to}'s filesystem was created anew: {reason}"));
    }
    if matches!(fresh, Fresh::Changed) {
        let line = changed_meanwhile(to);
        crate::stop::emit(&format!("recab: {line}"));
        notes.push(line);
    }
    if run.events {
        crate::stop::step("copy", "done");
    }
    let copied = Copied {
        from,
        to,
        recreated: recreated_because.is_some(),
        recreated_because,
        overwrote_previous: guarded.previous,
        notes,
        report,
    };
    Ok((copied, fresh))
}

/// What `recab boot-other --json` prints.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct BootOther {
    pub schema_version: u32,
    /// The root picked for the next boot only; `None` after `--cancel`.
    pub next_boot_once: Option<Slot>,
    /// Facts about the other root that do not stop it (a hand change, a
    /// clean unmounted root), and checks skipped by `--unchecked`.
    pub notes: Vec<String>,
}

/// Pick the other root for the next boot only (`cancel`: clear the pick).
/// Unless `unchecked`, the other root's checks run first and any problem
/// refuses. Unless `older`, a root that lacks changes of the booted one is
/// refused too ([`crate::guard::boot_other`]). A machine whose firmware variables cannot be changed gets the
/// boot-menu way as a BackendUnavailable error.
pub fn boot_other(cancel: bool, unchecked: bool, older: bool) -> Result<BootOther> {
    require_root("boot-other")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    if cancel {
        running.esp.set_one_time_pick(None)?;
        return Ok(BootOther {
            schema_version: 1,
            next_boot_once: None,
            notes: Vec::new(),
        });
    }
    let mut notes = Vec::new();
    if unchecked {
        notes.push(format!(
            "--unchecked: root {}'s filesystem, slot marker, init and unfinished writes were not checked",
            running.other()
        ));
    } else {
        let health = crate::proven::check_other(&running)?;
        if !health.healthy {
            return Err(refuse(format!(
                "root {} should not be started:\n  {}\n'recab boot-other --unchecked' picks it anyway.",
                running.other(),
                health.problems.join("\n  ")
            )));
        }
        notes = health.notes;
    }
    if !older {
        require_entry(&running)?;
        notes.extend(crate::guard::boot_other(&running)?);
    }
    match pick_other(&running)? {
        Picked::Next(slot) => Ok(BootOther {
            schema_version: 1,
            next_boot_once: Some(slot),
            notes,
        }),
        Picked::ChooseInMenu(text) => Err(classified(ErrorClass::BackendUnavailable, text)),
    }
}

/// How the other root starts at the next boot.
pub(crate) enum Picked {
    /// The one-time variable names it.
    Next(Slot),
    /// The firmware variables cannot be changed: the person picks it in
    /// the boot menu, as the text says.
    ChooseInMenu(String),
}

/// Refuse when the other root has no complete boot entry.
fn require_entry(running: &Running) -> Result<()> {
    let other = running.other();
    if running.esp.entry(Some(other))?.is_none() {
        let record = crate::other_record::read(running)?;
        let why = match crate::changes::half_written(record.as_ref()) {
            Some(half) => half.text(other),
            None => "Run 'recab copy' to write it.".to_string(),
        };
        return Err(refuse(format!("root {other} has no boot entry. {why}")));
    }
    if let Some(missing) = running.esp.missing_boot_file(other)? {
        return Err(refuse(format!(
            "root {other}'s entry loads '{missing}', which is missing; run 'recab copy' to give it the booted root's boot files"
        )));
    }
    Ok(())
}

/// Pick the other root for the next boot only, with the recab lock already
/// held by the caller. Refuses when its entry or a file it loads is missing:
/// there is nothing to start. The health checks are the caller's.
pub(crate) fn pick_other(running: &Running) -> Result<Picked> {
    require_entry(running)?;
    let other = running.other();
    let menu = |why: String| -> Result<Picked> {
        Ok(Picked::ChooseInMenu(format!(
            "the firmware variables cannot be changed here ({why}). To start root {other} once: restart, and choose '{}' in the boot menu (hold Space while the computer starts to open the boot menu). If root {other} finishes starting, it becomes the default.",
            running.esp.title(other)?
        )))
    };
    if let Some(why) = running.esp.firmware_unwritable() {
        return menu(why);
    }
    match running.esp.set_one_time_pick(Some(other)) {
        Ok(()) => Ok(Picked::Next(other)),
        Err(err) if error_class(&err) == Some(ErrorClass::BackendUnavailable) => {
            menu(format!("{err:#}"))
        }
        Err(err) => Err(err),
    }
}

/// What `recab started` found and did.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Started {
    pub booted: Slot,
    pub health: Health,
    /// The booted root became the boot default.
    pub made_default: bool,
    /// Startup finished on a root that is not the boot default, but a
    /// service failed that did not fail at the default root's last good
    /// start: the root stays running and is not made the default.
    pub held_back: bool,
    /// What failed that did not fail at the default root's last good start.
    pub new_failures: Vec<String>,
    /// Startup did not finish on a root that is not the boot default, so
    /// the machine is restarting into the default.
    pub restarting: bool,
    /// A boot entry was written, rewritten or removed to match the rules
    /// (both entries per root, the trial option only on the non-default).
    pub entries_reconciled: bool,
    /// This boot uses the shipped settings (`recab.settings=temporary`): a
    /// recovery boot. `started` only reported; it changed nothing.
    pub recovery: bool,
}

/// Run once per boot after startup: wait (at most `timeout`) for startup to
/// finish. `/run/recab/started.json` says `starting` meanwhile, then the
/// verdict.
/// - Finished (with or without a failed service) on the boot default: the
///   failures are the new norm (the baseline `last-good.json`).
/// - Finished on a root that is not the default: compared with the default
///   root's last good start. Nothing new failed: make it the default (three
///   steps) and write the baseline. Something new failed: held back, no
///   change and no restart; the next start goes back to the default.
/// - Ended in the init's emergency state or did not finish in time on a
///   root that is not the default: restart, when a root or another system
///   is set to start by default. Otherwise stay for repair.
/// - Otherwise (shutting down) change nothing.
///
/// Then, whatever the verdict, the entries are put in order and the other
/// root's checks run once. After a good start both roots are compared when an
/// older recab made the update ([`crate::changes::settle`]), and a copy that is
/// due (`recab copy-when days`) is made.
///
/// A boot from a shipped-settings entry (`recab.settings=temporary` on the
/// kernel command line) is a recovery boot: it only reports how startup
/// ended. It does not change the boot default, the baseline, record the
/// previous system, write or remove boot entries, prune the set-aside
/// settings or restart.
pub fn started(timeout: Duration) -> Result<Started> {
    use crate::proven::{write_started_state, StartedState};
    require_root("started")?;
    let running = Running::read()?;
    let boot_id = crate::proven::boot_id(&running);
    let state = |verdict: &str| StartedState {
        schema_version: 1,
        boot_id: boot_id.clone(),
        verdict: verdict.to_string(),
        ..StartedState::default()
    };
    if let Err(err) = write_started_state(&state("starting")) {
        eprintln!("recab: warning: {err:#}");
    }
    let health = crate::init_system::health(&running.target, timeout)?;
    let mut result = Started {
        booted: running.booted,
        health,
        made_default: false,
        held_back: false,
        new_failures: Vec::new(),
        restarting: false,
        entries_reconciled: false,
        recovery: false,
    };
    let finished = |mut s: StartedState, health: &Health| {
        s.failed = health.failed.clone();
        s.failed_unlisted = health.failed_unlisted.clone();
        s.init = Some(health.init.to_string());
        s
    };
    if recovery_boot(&running.target)? {
        result.recovery = true;
        let verdict = if running.esp.default_slot()? == Some(running.booted) {
            "default"
        } else {
            "inconclusive"
        };
        let _ = write_started_state(&finished(state(verdict), &result.health));
        return Ok(result);
    }
    let lock = running.target.lock()?;
    // `recab keep` may have run while startup ran.
    let kept = crate::proven::started_state(&running).is_some_and(|s| s.kept);
    match running.esp.reconcile_entries(running.booted) {
        Ok(done) => {
            result.entries_reconciled |= !done.is_empty();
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
    let (booted, other) = (running.booted, running.other());
    let health = result.health.clone();
    let init = health.init.to_string();
    let default = running.esp.default()?;
    let is_default = matches!(default, crate::boot::Default::Root(slot) if slot == booted);
    let mut verdict = state("inconclusive");
    verdict.kept = kept;
    match health.startup {
        Startup::Running | Startup::Failed if is_default => {
            verdict = finished(
                StartedState {
                    verdict: "default".into(),
                    ..verdict
                },
                &health,
            );
            if let Err(err) = crate::proven::write_last_good(&running, &init, &health.failed) {
                eprintln!("recab: warning: the baseline of this start could not be written: {err:#}");
            }
            // Cut off right after this root became the default: the record is
            // still the one the other root left about this one.
            if crate::other_record::last(&running)?.is_some_and(|last| last.slot == booted) {
                if let Err(err) = crate::other_record::record_previous(&running) {
                    eprintln!("recab: warning: recording that root {other} is the previous system failed: {err:#}");
                }
            }
        }
        Startup::Running | Startup::Failed => {
            let default_slot = match default {
                crate::boot::Default::Root(slot) => Some(slot),
                _ => None,
            };
            let new = default_slot.and_then(|d| {
                crate::proven::new_failures(
                    &running,
                    d,
                    &init,
                    &health.failed,
                    health.failed_unlisted.as_deref(),
                )
            });
            let new = match (new, &health.failed_unlisted) {
                (Some(new), _) => new,
                (None, Some(why)) => vec![format!("(failed services could not be listed: {why})")],
                (None, None) => Vec::new(),
            };
            if !new.is_empty() && !kept {
                eprintln!(
                    "recab: root {booted} finished starting, but {} failed, which started on root {other}. Root {booted} stays running until the next start, which goes back to root {other}. To keep root {booted}, run 'recab keep'.",
                    new.join(", ")
                );
                if let Err(err) = crate::proven::write_fell_back(&running, default_slot, "next_start", &new) {
                    eprintln!("recab: warning: the record of this fall back could not be written: {err:#}");
                }
                result.held_back = true;
                result.new_failures = new.clone();
                verdict = finished(
                    StartedState {
                        verdict: "held_back".into(),
                        new_failures: new,
                        baseline_slot: default_slot,
                        ..verdict
                    },
                    &health,
                );
            } else {
                if let Err(err) = running.esp.make_default(booted) {
                    // Say how this start ended and check the other root before
                    // reporting the failure: status must not keep saying
                    // `starting`, and the checks run once per boot.
                    let _ = write_started_state(&finished(verdict, &health));
                    crate::stop::arm_signals();
                    crate::copy_when::step_back();
                    check_other_once(&running, None);
                    return Err(err);
                }
                result.made_default = true;
                let prev_fp = match crate::other_record::record_previous(&running) {
                    Ok(fp) => fp,
                    Err(err) => {
                        eprintln!(
                            "recab: warning: root {other} is the previous system now, but recording that failed: {err:#}"
                        );
                        None
                    }
                };
                if let Err(err) = crate::proven::write_last_good(&running, &init, &health.failed) {
                    eprintln!("recab: warning: the baseline of this start could not be written: {err:#}");
                }
                verdict = finished(StartedState { verdict: "made_default".into(), ..verdict }, &health);
                if let Err(err) = write_started_state(&verdict) {
                    eprintln!("recab: warning: {err:#}");
                }
                match running.esp.reconcile_trial() {
                    Ok(changed) => result.entries_reconciled |= changed,
                    Err(err) => eprintln!(
                        "recab: warning: the trial option of the boot entries could not be put in order ({err:#})"
                    ),
                }
                crate::stop::arm_signals();
                crate::copy_when::step_back();
                check_other_once(&running, prev_fp.as_deref());
                let combining = crate::other_record::read(&running)?
                    .is_some_and(|record| record.overwriting == Some(Overwrite::Combine));
                if !combining {
                    if let Err(err) = crate::combine::forget(&running) {
                        eprintln!("recab: warning: {err:#}");
                    }
                }
                drop(lock);
                let settled = running
                    .target
                    .lock()
                    .and_then(|_lock| crate::changes::settle(&running));
                if let Err(err) = settled {
                    eprintln!("recab: warning: the two roots were not compared after the update; the next change or 'recab changes' does that: {err:#}");
                }
                match crate::copy_when::copy_if_due() {
                    Ok(done) => {
                        if let Some(note) = done.note {
                            eprintln!("recab: {note}");
                        }
                    }
                    Err(err) => eprintln!("recab: warning: the copy that is due was not made: {err:#}"),
                }
                return Ok(result);
            }
        }
        Startup::Emergency | Startup::TimedOut if !is_default => {
            let target = match &default {
                crate::boot::Default::Root(slot) => Some(format!("root {slot}")),
                crate::boot::Default::Foreign(id) => Some(format!("the entry '{id}'")),
                crate::boot::Default::None => None,
            };
            match target {
                Some(target) => {
                    eprintln!(
                        "recab: root {booted} {}; it is not the boot default, so the machine restarts into the default ({target})",
                        health.describe(timeout)
                    );
                    let _ = write_started_state(&finished(StartedState { verdict: "restarting".into(), ..verdict }, &health));
                    let back_to = match default {
                        crate::boot::Default::Root(slot) => Some(slot),
                        _ => None,
                    };
                    // On disk before the restart is asked for.
                    if let Err(err) = crate::proven::write_fell_back(&running, back_to, "restarted", &[]) {
                        eprintln!("recab: warning: the record of this fall back could not be written: {err:#}");
                    }
                    crate::init_system::reboot(running.target.init()?)?;
                    result.restarting = true;
                    return Ok(result);
                }
                None => {
                    eprintln!(
                        "recab: root {booted} {}; no other root or system is set to start by default, so the machine stays here for repair. 'recab copy' from a working root, or start the live medium.",
                        health.describe(timeout)
                    );
                    verdict = finished(verdict, &health);
                }
            }
        }
        _ => verdict = finished(verdict, &health),
    }
    if let Err(err) = write_started_state(&verdict) {
        eprintln!("recab: warning: {err:#}");
    }
    match running.esp.reconcile_trial() {
        Ok(changed) => result.entries_reconciled |= changed,
        Err(err) => eprintln!(
            "recab: warning: the trial option of the boot entries could not be put in order ({err:#})"
        ),
    }
    crate::stop::arm_signals();
    if matches!(verdict.verdict.as_str(), "default" | "made_default") {
        crate::copy_when::step_back();
    }
    check_other_once(&running, None);
    // A combine that finished and was cut off before it removed what it saved.
    let combining = crate::other_record::read(&running)?
        .is_some_and(|record| record.overwriting == Some(Overwrite::Combine));
    if !combining {
        if let Err(err) = crate::combine::forget(&running) {
            eprintln!("recab: warning: {err:#}");
        }
    }
    drop(lock);
    if matches!(verdict.verdict.as_str(), "default" | "made_default") {
        let settled = running
            .target
            .lock()
            .and_then(|_lock| crate::changes::settle(&running));
        if let Err(err) = settled {
            eprintln!("recab: warning: the two roots were not compared after the update; the next change or 'recab changes' does that: {err:#}");
        }
        match crate::copy_when::copy_if_due() {
            Ok(done) => {
                if let Some(note) = done.note {
                    eprintln!("recab: {note}");
                }
            }
            Err(err) => eprintln!("recab: warning: the copy that is due was not made: {err:#}"),
        }
    }
    Ok(result)
}

/// `started`'s once-per-boot check of the other root (cached for `status`);
/// problems and failures are printed, never fatal.
fn check_other_once(running: &Running, verified_fingerprint: Option<&str>) {
    let other = running.other();
    match running.esp.entry(Some(other)) {
        Ok(Some(_)) => {}
        Ok(None) => return,
        Err(err) => {
            eprintln!("recab: warning: root {other}'s entry could not be read: {err:#}");
            return;
        }
    }
    match crate::proven::check_other_with_fingerprint(running, verified_fingerprint) {
        Ok(h) => {
            for problem in &h.problems {
                eprintln!("recab: root {other}: {problem}");
            }
        }
        Err(err) => eprintln!("recab: warning: root {other} could not be checked: {err:#}"),
    }
}

/// What `recab keep` did.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Kept {
    pub schema_version: u32,
    pub booted: Slot,
    /// The root that is the previous system now.
    pub previous: Slot,
    /// The booted root became the boot default (`false`: it was already).
    pub made_default: bool,
}

/// `recab keep`: make the booted root the boot default now, whatever its
/// startup said, with the same three steps as `started`, and end a held-back
/// state. The baseline is written when startup has finished (its failed
/// list is known); while startup runs, `started` writes it when it ends.
pub fn keep() -> Result<Kept> {
    use crate::proven::{started_state, write_started_state, StartedState};
    require_root("keep")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let (booted, other) = (running.booted, running.other());
    let made_default = running.esp.default_slot()? != Some(booted);
    if made_default {
        running.esp.make_default(booted)?;
        if let Err(err) = crate::other_record::record_previous(&running) {
            eprintln!(
                "recab: warning: root {other} is the previous system now, but recording that failed: {err:#}"
            );
        }
    }
    // A root held back at this start is kept after all.
    if let Err(err) = crate::proven::forget_fell_back(&running) {
        eprintln!("recab: warning: the record that root {booted} did not start well could not be removed: {err:#}");
    }
    let before = started_state(&running);
    let ended = before
        .as_ref()
        .filter(|s| s.verdict != "starting")
        .and_then(|s| s.init.clone().map(|init| (init, s.failed.clone())));
    // No state: `recab started` did not run at this boot, so nothing is
    // waiting for startup; the root is the default now.
    let mut after = before.unwrap_or_else(|| StartedState {
        schema_version: 1,
        boot_id: crate::proven::boot_id(&running),
        verdict: "made_default".into(),
        ..StartedState::default()
    });
    after.kept = true;
    after.new_failures.clear();
    match ended {
        Some((init, failed)) => {
            crate::proven::write_last_good(&running, &init, &failed)?;
            after.verdict = "made_default".into();
        }
        None if after.verdict != "starting" => after.verdict = "made_default".into(),
        None => {}
    }
    write_started_state(&after)?;
    Ok(Kept {
        schema_version: 1,
        booted,
        previous: other,
        made_default,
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
