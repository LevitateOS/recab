//! Whether the booted root is proven, and what recab knows about this boot
//! and the other root, in five small files:
//!
//! - `/run/recab/started.json`: this boot's startup verdict, written by
//!   `recab started` (`starting` when it begins, then `default`,
//!   `made_default`, `held_back`, `restarting` or `inconclusive`) and by
//!   `recab keep` (`kept`). Read by `status`.
//! - `/var/lib/recab/last-good.json`: the failed services of the last start
//!   of the current default root that finished and became (or was) the
//!   default. A trial is held back when something fails that did not fail
//!   there.
//! - `/var/lib/recab/fell-back.json`: the last time a root did not start well
//!   and the machine went, or goes at the next start, back to the default.
//!   Written by `recab started`; `recab keep` removes it when it keeps the
//!   root it names, in the same start.
//! - `/var/lib/recab/fell-back-since.json`: what became of that root after
//!   it. It belongs to the start it names by its boot id, so no clock is
//!   compared: every write into the root is noted here when it begins, and so
//!   is a start of it that went well. recmcp reads `fell-back.json` as news,
//!   so that file is left as it was written.
//! - `/run/recab/other-health.json`: the other root's checks, run under the
//!   lock by `boot-other`, update step 5 and `started` (once per boot), and
//!   removed when a write into the other root begins. `status` only reads it.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::ab::Running;
use crate::changes::{half_written, Half};
use crate::Slot;

const STARTED_FILE: &str = "/run/recab/started.json";
const HEALTH_FILE: &str = "/run/recab/other-health.json";
const LAST_GOOD: &str = "last-good.json";
const FELL_BACK: &str = "fell-back.json";
const FELL_BACK_SINCE: &str = "fell-back-since.json";
/// Seconds `e2fsck -n` may take on the other root before its state counts
/// as unknown.
const OTHER_FSCK_SECS: u64 = 30;

/// This boot's id, which ties the `/run` files to the boot that wrote them.
pub(crate) fn boot_id(running: &Running) -> String {
    std::fs::read_to_string(running.target.proc_dir.join("sys/kernel/random/boot_id"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// `/run/recab/started.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct StartedState {
    pub schema_version: u32,
    pub boot_id: String,
    pub verdict: String,
    #[serde(default)]
    pub new_failures: Vec<String>,
    /// The root whose last good start the verdict compared with.
    #[serde(default)]
    pub baseline_slot: Option<Slot>,
    /// `recab keep` ran during startup: `started` makes this root the
    /// default and writes the baseline without judging.
    #[serde(default)]
    pub kept: bool,
    /// The failed services of this start, once it finished (for `keep`).
    #[serde(default)]
    pub failed: Vec<String>,
    #[serde(default)]
    pub failed_unlisted: Option<String>,
    #[serde(default)]
    pub init: Option<String>,
    /// Number of settings in `/var/lib/recab/etc/upper` that hide what this
    /// root ships, recorded when `started` ends in `made_default` or
    /// `held_back`. Count only (no `/etc` paths leak to non-root callers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_settings_count: Option<usize>,
}

pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut text = serde_json::to_vec_pretty(value)?;
    text.push(b'\n');
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("creating '{}'", parent.display()))?;
    }
    target_root::write_durable(path, &text, Some(0o644)).with_context(|| format!("writing '{}'", path.display()))
}

pub(crate) fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_str(&target_root::read_optional(path).ok()??).ok()
}

/// This boot's started state, if `recab started` or `keep` wrote one.
pub(crate) fn started_state(running: &Running) -> Option<StartedState> {
    read_json::<StartedState>(Path::new(STARTED_FILE)).filter(|s| s.boot_id == boot_id(running))
}

/// When [`STARTED_FILE`] was written (seconds, nanoseconds, by the clock as it
/// was then).
pub(crate) fn started_at() -> Option<(i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(STARTED_FILE).ok()?;
    Some((meta.mtime(), meta.mtime_nsec()))
}

pub(crate) fn write_started_state(state: &StartedState) -> Result<()> {
    write_json(Path::new(STARTED_FILE), state)
}

/// `/var/lib/recab/last-good.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LastGood {
    pub schema_version: u32,
    pub slot: Slot,
    pub boot_id: String,
    pub init: String,
    pub failed: Vec<String>,
    pub at: String,
}

fn last_good_path(running: &Running) -> PathBuf {
    running.target.state_dir.join(LAST_GOOD)
}

pub(crate) fn last_good(running: &Running) -> Option<LastGood> {
    read_json(&last_good_path(running))
}

/// Record the booted root's start as the last good one (the caller holds
/// the lock): its failed services are the norm later trials are judged by.
/// What an earlier start of it did is over.
pub(crate) fn write_last_good(running: &Running, init: &str, failed: &[String]) -> Result<()> {
    note_since(running, running.booted, |since| since.started_well = true);
    write_json(
        &last_good_path(running),
        &LastGood {
            schema_version: 1,
            slot: running.booted,
            boot_id: boot_id(running),
            init: init.to_string(),
            failed: failed.to_vec(),
            at: crate::time::now(),
        },
    )
}

/// `/var/lib/recab/fell-back.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct FellBack {
    pub schema_version: u32,
    /// The root that did not start well.
    pub root: Slot,
    /// The root it goes back to; `None` when the default is no root.
    pub back_to: Option<Slot>,
    /// `next_start` (it stays running until then) or `restarted`.
    pub how: String,
    pub boot_id: String,
    pub found_at: String,
    pub failures: Vec<String>,
}

fn fell_back_path(running: &Running) -> PathBuf {
    running.target.state_dir.join(FELL_BACK)
}

/// Record that the booted root did not start well, over any earlier record
/// (the caller holds the lock).
pub(crate) fn write_fell_back(
    running: &Running,
    back_to: Option<Slot>,
    how: &str,
    failures: &[String],
) -> Result<()> {
    write_json(
        &fell_back_path(running),
        &FellBack {
            schema_version: 1,
            root: running.booted,
            back_to,
            how: how.to_string(),
            boot_id: boot_id(running),
            found_at: crate::time::now(),
            failures: failures.to_vec(),
        },
    )
}

/// Remove the record when it is of the booted root and of this boot: that
/// root is kept after all (the caller holds the lock).
pub(crate) fn forget_fell_back(running: &Running) -> Result<()> {
    let path = fell_back_path(running);
    let ours = read_json::<FellBack>(&path)
        .is_some_and(|f| f.root == running.booted && f.boot_id == boot_id(running));
    if !ours {
        return Ok(());
    }
    std::fs::remove_file(&path)
        .and_then(|()| std::fs::File::open(&running.target.state_dir)?.sync_all())
        .with_context(|| format!("removing '{}'", path.display()))
}

/// `/var/lib/recab/fell-back-since.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Since {
    schema_version: u32,
    /// The start that [`FellBack`] tells of. With another one, this says
    /// nothing.
    boot_id: String,
    /// Something was written into the root after it.
    changed: bool,
    /// The root started well after it.
    started_well: bool,
    /// The root as it was when it was first looked at after it. While it was
    /// tried it was locked.
    fingerprint: Option<String>,
}

/// The last start that did not go well, when it was of `root`, and what
/// became of that root since.
fn tried(running: &Running, root: Slot) -> Option<(FellBack, Since)> {
    let fell = read_json::<FellBack>(&fell_back_path(running)).filter(|f| f.root == root)?;
    let since = read_json::<Since>(&running.target.state_dir.join(FELL_BACK_SINCE))
        .filter(|since| since.boot_id == fell.boot_id)
        .unwrap_or_else(|| Since {
            schema_version: 1,
            boot_id: fell.boot_id.clone(),
            ..Since::default()
        });
    Some((fell, since))
}

/// Change what is noted, when the last start that did not go well was of
/// `root` (the caller holds the lock). It only says what happened, so a
/// failure stops nothing.
fn note_since(running: &Running, root: Slot, change: impl FnOnce(&mut Since)) {
    let Some((_, before)) = tried(running, root) else {
        return;
    };
    let mut after = before.clone();
    change(&mut after);
    if after == before {
        return;
    }
    if let Err(err) = write_json(&running.target.state_dir.join(FELL_BACK_SINCE), &after) {
        crate::stop::emit(&format!("recab: warning: {err:#}"));
    }
}

/// A write into the other root begins (the caller holds the lock).
pub(crate) fn note_write(running: &Running) {
    note_since(running, running.other(), |since| since.changed = true);
}

/// Look whether the other root, which did not start well, was changed by hand
/// since (the caller holds the lock). The first look after that start is what
/// later ones compare with. `print` reads its fingerprint; it is asked only
/// when that matters.
pub(crate) fn look_since(running: &Running, print: impl FnOnce() -> Result<Option<String>>) {
    note_since(running, running.other(), |since| {
        if since.changed || since.started_well {
            return;
        }
        match print() {
            Ok(None) => {}
            Ok(now) if since.fingerprint.is_none() => since.fingerprint = now,
            Ok(now) => since.changed = now != since.fingerprint,
            Err(err) => crate::stop::emit(&format!("recab: warning: {err:#}")),
        }
    });
}

/// The other root was started, did not start well, and has not started well
/// since.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DidNotStart {
    /// When that was found (RFC 3339, UTC).
    pub found_at: String,
    /// What failed there and not on the root it went back to. When the start
    /// did not finish: what had failed, or was still starting. Can be empty.
    pub failures: Vec<String>,
    /// How the computer went back: `restarted` at once, because the start did
    /// not finish, or at the `next_start`, because something failed.
    pub how: String,
    /// The root it went back to; `None` when no root was the boot default.
    pub back_to: Option<Slot>,
    /// Something was written into the root after it, so the next start may go
    /// another way: by a copy, an update or Recipe, or by hand as far as recab
    /// looked.
    pub changed_since: bool,
}

pub(crate) fn did_not_start(running: &Running) -> Option<DidNotStart> {
    let (fell, since) = tried(running, running.other())?;
    (!since.started_well).then_some(DidNotStart {
        found_at: fell.found_at,
        failures: fell.failures,
        how: fell.how,
        back_to: fell.back_to,
        changed_since: since.changed,
    })
}

/// What failed at this start that did not fail at the last good start of
/// the default root `default`; `None` when there is no usable baseline (no
/// file, another root's, another init): then the start is judged as before,
/// by finishing alone. An unreadable failed list is a new failure.
pub(crate) fn new_failures(
    running: &Running,
    default: Slot,
    init: &str,
    failed: &[String],
    unlisted: Option<&str>,
) -> Option<Vec<String>> {
    let mut new = match last_good(running) {
        Some(base) if base.slot == default && base.init == init => {
            failed.iter().filter(|f| !base.failed.contains(f)).cloned().collect::<Vec<_>>()
        }
        _ if unlisted.is_none() => return None,
        _ => Vec::new(),
    };
    if let Some(why) = unlisted {
        new.push(format!("(failed services could not be listed: {why})"));
    }
    Some(new)
}

/// The other root's checks, cached for this boot.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtherHealth {
    pub schema_version: u32,
    pub boot_id: String,
    /// No problem found.
    pub healthy: bool,
    /// Why it should not be started, as facts with the way forward.
    pub problems: Vec<String>,
    /// Facts that do not stop it (a clean unmounted root).
    pub notes: Vec<String>,
}

/// The cached checks of this boot, if any write has not removed them.
pub(crate) fn cached_health(running: &Running) -> Option<OtherHealth> {
    read_json::<OtherHealth>(Path::new(HEALTH_FILE)).filter(|h| h.boot_id == boot_id(running))
}

/// Remove the cached checks: a write into the other root begins.
pub(crate) fn forget_health() {
    let _ = std::fs::remove_file(HEALTH_FILE);
}

/// Run the other root's checks (the caller holds the lock) and cache them.
/// Cheapest first: mounted (else `e2fsck -n`, bounded), its slot marker,
/// its init, no unfinished Recipe write.
pub(crate) fn check_other(running: &Running) -> Result<OtherHealth> {
    let other = running.other();
    let mut problems = Vec::new();
    let mut notes = Vec::new();
    let device = crate::other::device(running.record.uuid(other))?;
    // The filesystem device: an encrypted other root opens with this root's
    // disk key. A container the key does not open is a problem, not an
    // error: copy recreates it.
    let fsdev = match crate::luks::open_other(&device, &format!("root {other}")) {
        Ok(fsdev) => fsdev,
        Err(err) => {
            problems.push(format!("{err:#}. 'recab copy --fresh' creates it anew."));
            let health = OtherHealth {
                schema_version: 1,
                boot_id: boot_id(running),
                healthy: false,
                problems,
                notes,
            };
            write_json(Path::new(HEALTH_FILE), &health)?;
            return Ok(health);
        }
    };
    let mounted = running.other_mount()?;
    let mut temporary = None;
    let point = match &mounted {
        Some(point) => Some(point.clone()),
        None => match e2fsck_clean(&fsdev) {
            Fsck::Clean => {
                notes.push(format!("root {other} is not mounted; its filesystem is marked clean"));
                let at = Path::new(crate::other::OTHER_MOUNT).with_file_name("health");
                match crate::other::Mounted::new(&fsdev, &at, "ro,noload,nosuid,nodev,noexec") {
                    Ok(m) => {
                        let p = m.point.clone();
                        temporary = Some(m);
                        Some(p)
                    }
                    Err(err) => {
                        problems.push(format!(
                            "root {other}'s filesystem does not mount ({err:#}). 'recab copy --fresh' creates it anew."
                        ));
                        None
                    }
                }
            }
            Fsck::TimedOut => {
                problems.push(format!(
                    "e2fsck -n did not finish within {OTHER_FSCK_SECS} s, so the state of root {other}'s filesystem is unknown. 'recab copy --fresh' creates it anew."
                ));
                None
            }
            Fsck::Errors(code) => {
                problems.push(format!(
                    "root {other}'s filesystem has errors (e2fsck -n exit {code}), so this boot did not mount it. 'recab copy --fresh' creates it anew."
                ));
                None
            }
        },
    };
    if let Some(point) = &point {
        let root = crate::filesystem::Root::open(point)?;
        let want_var = booted_marker_var(running);
        match root.optional_text(Path::new(recinit::installed::IMMUTABLE_CONFIG))? {
            None => problems.push(format!(
                "root {other} has no slot marker (/{}), so its initramfs would refuse it. 'recab copy' writes it.",
                recinit::installed::IMMUTABLE_CONFIG
            )),
            Some(text) => {
                let fields: Vec<&str> = text.split_whitespace().collect();
                let booted_uuid = running.record.uuid(running.booted);
                let ok = matches!(fields.as_slice(), [slot, var, back]
                    if *slot == other.to_string()
                        && want_var.as_deref().is_none_or(|v| v.eq_ignore_ascii_case(var))
                        && back.trim_start_matches("PARTUUID=").eq_ignore_ascii_case(booted_uuid));
                if !ok {
                    problems.push(format!(
                        "root {other}'s slot marker says '{}', not root {other} of this machine. 'recab copy' writes it.",
                        text.trim()
                    ));
                }
            }
        }
        let init = recinit::live::SWITCH_ROOT_INIT.trim_start_matches('/');
        let executable = root
            .open_resolved(Path::new(init))
            .ok()
            .flatten()
            .and_then(|f| f.metadata().ok())
            .is_some_and(|m| {
                use std::os::unix::fs::PermissionsExt;
                m.is_file() && m.permissions().mode() & 0o111 != 0
            });
        if !executable {
            problems.push(format!(
                "its init does not resolve: /{init} in root {other} is not an executable file, so root {other} cannot start. 'recab copy --fresh' makes it exactly the booted root."
            ));
        }
    }
    let record = crate::other_record::read(running).unwrap_or_else(|err| {
        problems.push(format!("{err:#}"));
        None
    });
    if let Some(half @ (Half::Copy | Half::Merge)) = half_written(record.as_ref()) {
        problems.push(half.text(other));
    }
    if let Some(writing) = record.as_ref().and_then(|r| r.writing.as_ref()) {
        let what = writing.by.as_deref().map(|b| format!("'{b}', ")).unwrap_or_default();
        problems.push(format!(
            "a system change into root {other} ({what}process {}, started {}) did not finish. Run the same command again to finish it, or 'recab copy --fresh'.",
            writing.pid,
            crate::time::local_clock(&writing.since)
        ));
    }
    drop(temporary);
    let health = OtherHealth {
        schema_version: 1,
        boot_id: boot_id(running),
        healthy: problems.is_empty(),
        problems,
        notes,
    };
    write_json(Path::new(HEALTH_FILE), &health)?;
    Ok(health)
}

/// The `/var` field of the booted root's slot marker.
fn booted_marker_var(running: &Running) -> Option<String> {
    let text = crate::filesystem::Root::open(&running.target.root)
        .ok()?
        .optional_text(Path::new(recinit::installed::IMMUTABLE_CONFIG))
        .ok()??;
    text.split_whitespace().nth(1).map(str::to_string)
}

enum Fsck {
    Clean,
    TimedOut,
    Errors(i32),
}

/// `e2fsck -n` (read-only, no forced full check) on `device`, killed after
/// [`OTHER_FSCK_SECS`].
fn e2fsck_clean(device: &Path) -> Fsck {
    let Ok(mut child) = std::process::Command::new("e2fsck")
        .arg("-n")
        .arg(device)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return Fsck::Errors(-1);
    };
    let deadline = Instant::now() + Duration::from_secs(OTHER_FSCK_SECS);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return match status.code() {
                    Some(0) => Fsck::Clean,
                    Some(code) => Fsck::Errors(code),
                    None => Fsck::Errors(-1),
                };
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Fsck::TimedOut;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return Fsck::Errors(-1),
        }
    }
}
