//! Whether the booted root is proven, and what recab knows about this boot
//! and the other root, in four small files:
//!
//! - `/run/recab/started.json`: this boot's startup verdict, written by
//!   `recab started` (`starting` when it begins, then `default`,
//!   `made_default`, `held_back`, `restarting` or `inconclusive`) and by
//!   `recab keep` (`kept`). Read by `status` and by the write rule.
//! - `/var/lib/recab/last-good.json`: the failed services of the last start
//!   of the current default root that finished and became (or was) the
//!   default. A trial is held back when something fails that did not fail
//!   there.
//! - `/var/lib/recab/fell-back.json`: the last time a root did not start well
//!   and the machine went, or goes at the next start, back to the default.
//!   Written by `recab started`; `recab keep` removes it when it keeps the
//!   root it names, in the same start.
//! - `/run/recab/other-health.json`: the other root's checks, run under the
//!   lock by `boot-other`, update step 5 and `started` (once per boot), and
//!   removed when a write into the other root begins. `status` only reads it.
//!
//! The write rule ([`require_proven`]): while the booted root is not the
//! boot default and the other root can be started, nothing writes the other
//! root: it is the root that starts if the booted one fails. `recab keep`
//! ends the trial.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::ab::Running;
use crate::changes::{half_written, Half};
use crate::error::refuse;
use crate::Slot;

const STARTED_FILE: &str = "/run/recab/started.json";
const HEALTH_FILE: &str = "/run/recab/other-health.json";
const LAST_GOOD: &str = "last-good.json";
const FELL_BACK: &str = "fell-back.json";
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
pub(crate) fn write_last_good(running: &Running, init: &str, failed: &[String]) -> Result<()> {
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
    /// Facts that do not stop it (a hand change, a clean unmounted root).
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
/// its init, no unfinished Recipe write. A hand change is a note.
pub(crate) fn check_other(running: &Running) -> Result<OtherHealth> {
    check_other_with_fingerprint(running, None)
}

pub(crate) fn check_other_with_fingerprint(
    running: &Running,
    verified_fingerprint: Option<&str>,
) -> Result<OtherHealth> {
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
            problems.push(format!("{err:#}. 'recab copy --discard-changes' creates it anew."));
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
                            "root {other}'s filesystem does not mount ({err:#}). 'recab copy --discard-changes' creates it anew."
                        ));
                        None
                    }
                }
            }
            Fsck::TimedOut => {
                problems.push(format!(
                    "e2fsck -n did not finish within {OTHER_FSCK_SECS} s, so the state of root {other}'s filesystem is unknown. 'recab copy --discard-changes' creates it anew."
                ));
                None
            }
            Fsck::Errors(code) => {
                problems.push(format!(
                    "root {other}'s filesystem has errors (e2fsck -n exit {code}), so this boot did not mount it. 'recab copy --discard-changes' creates it anew."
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
                "its init does not resolve: /{init} in root {other} is not an executable file, so root {other} cannot start. 'recab copy' makes it a copy of the booted root."
            ));
        }
    }
    let record = crate::other_record::read(running)?;
    if let Some(half @ (Half::Copy | Half::Combine)) = half_written(record.as_ref()) {
        problems.push(half.text(other));
    }
    if let Some(writing) = record.as_ref().and_then(|r| r.writing.as_ref()) {
        let what = writing.by.as_deref().map(|b| format!("'{b}', ")).unwrap_or_default();
        problems.push(format!(
            "a system change into root {other} ({what}process {}, started {}) did not finish. Run the same command again to finish it, or 'recab copy --discard-changes'.",
            writing.pid,
            crate::time::local_clock(&writing.since)
        ));
    }
    if let (Some(rec), Some(point)) = (record.as_ref(), point.as_ref()) {
        if rec.writing.is_none() {
            if let Some(recorded) = &rec.fingerprint {
                let matches = match verified_fingerprint {
                    Some(fp) => fp == recorded,
                    None => &crate::other_record::fingerprint(point)? == recorded,
                };
                if !matches {
                    notes.push(format!(
                        "root {other} was changed after recab or Recipe last wrote it ('recab compare' lists the differences)"
                    ));
                }
            }
        }
        if rec.changed_by_hand {
            notes.push(format!("root {other} was changed by hand"));
        }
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
            Ok(None) if crate::stop::is_stopped() || Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Fsck::TimedOut;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return Fsck::Errors(-1),
        }
    }
}

/// The write rule: refuse (exit 21) while the booted root is not the boot
/// default and the other root can be started. `recab keep` overrides.
pub(crate) fn require_proven(running: &Running) -> Result<()> {
    let (booted, other) = (running.booted, running.other());
    if running.esp.default_slot()? == Some(booted) || running.esp.missing_boot_file(other)?.is_some() {
        return Ok(());
    }
    let state = started_state(running);
    let text = match state.as_ref().map(|s| s.verdict.as_str()) {
        Some("starting") => format!(
            "Root {booted} started at this boot and has not finished starting yet, so it is not the boot default. \
Root {other} is the boot default: the root that starts if {booted} fails. Writing root {other} now would overwrite it. \
Wait until startup finishes ('recab health' waits for it), or run 'recab keep' to make root {booted} the default now."
        ),
        Some("held_back") => format!(
            "Root {booted} finished starting, but these services failed that started on root {other}: {}. \
Root {booted} was not made the boot default, so the next start goes back to root {other}. \
Writing root {other} now would overwrite it. To keep root {booted} anyway, run 'recab keep', then run the command again.",
            state.map(|s| s.new_failures.join(", ")).unwrap_or_default()
        ),
        _ => format!(
            "Root {booted} is not the boot default, and root {other} can be started: it is the root that starts if {booted} fails \
(the default names another entry, or making {booted} the default did not happen). Writing root {other} now would overwrite it. \
Run 'recab keep' to make root {booted} the default, then run the command again."
        ),
    };
    Err(refuse(text))
}
