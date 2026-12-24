//! What the other root holds (`/var/lib/recab/other.json`).
//!
//! - `holds`: `copy` after `recab copy`, `update` (with `serial`) after
//!   `recab update`, `previous` when `recab started` made the booted root the
//!   default; `null` while recab overwrites the root (and when no write
//!   recorded what it holds since).
//! - `fingerprint`: one `stat` pass over the other root, its own filesystem
//!   only: every node's path, kind, size, inode number, change time (ctime,
//!   which only raw disk access can set back), mode and owner. No content.
//! - `changed_by_hand`: set by `recab other-check` when the root differs
//!   from the record; kept by every later record; cleared only by a copy or
//!   update that overwrites the root.
//! - `writing`: `{"pid": N, "since": "<RFC 3339>", "by": "<command>"}`
//!   while a Recipe writes into the root: set by `recab other-check` (N is
//!   the Recipe's pid: the `--pid` given, else recab's parent process; `by`
//!   is `--by`, else that process's command line), cleared by
//!   `recab other-written` and by every copy or update that overwrites the
//!   root. Left set when that Recipe stopped before `other-written`: then
//!   the next `other-check` or the guard of `copy` and `update` (which hold
//!   recab's lock, as every writer does) sees that it is not its own
//!   ([`Writing::interrupted`]) and the root's difference
//!   from the record is that Recipe's unfinished write, not a hand change.
//!   Absent from the file when not set. [`set_writing`] sets it; every
//!   record built by [`record`] (copy, update, `other-written`, `started`)
//!   has it cleared; [`Writing::interrupted`] tells a stopped write.
//!
//! - `overwriting`: why recab overwrites the root (`copy`, `discard`,
//!   `combine`): set before the first write, gone with the record of the
//!   finished root. While it is there the root is half-written.
//!
//! - `recorded`: `written` again, by every recab that keeps a base. A recab
//!   before 0.4.0 changes only `written`, which tells its records apart.
//! - `as_copied`: the other root is as it was when the booted one was made
//!   from it by an update of such a recab ([`previous`]).
//!
//! recab alone writes the file, under its lock, by rename. Fields it does
//! not know are kept. After writing it reads the file and the root again: a
//! difference is an error, never a silent pass.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::ab::Running;
use crate::error::refuse;
use crate::target::require_root;
use crate::Slot;

/// The record's file, in recab's directory on the shared `/var`.
const RECORD: &str = "other.json";
const RECORD_SCHEMA_VERSION: u32 = 1;

/// What the other root holds.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Holds {
    /// A copy of the booted root (`recab copy`).
    Copy,
    /// A release (`recab update`; `serial` names it).
    Update,
    /// The system that ran before the booted root became the default.
    Previous,
}

impl std::fmt::Display for Holds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Holds::Copy => "copy",
            Holds::Update => "update",
            Holds::Previous => "previous",
        })
    }
}

/// A Recipe write into the other root that began and was not recorded as
/// finished (`other.json` `writing`).
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writing {
    /// The writing Recipe's process id.
    pub pid: u32,
    /// When `recab other-check` recorded the write's start (RFC 3339, UTC).
    pub since: String,
    /// The command that writes (`--by`, else the writer's command line).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

impl Writing {
    /// A write by process `pid` that begins now.
    pub(crate) fn begin(pid: u32, by: Option<String>) -> Writing {
        Writing {
            pid,
            since: crate::time::now(),
            by,
        }
    }

    /// The recorded write is not `caller`'s own, so it was interrupted:
    /// every writer of the other root holds recab's lock, and the guard and
    /// `other-check` run under it, so no other write can be running now.
    pub fn interrupted(&self, caller: u32) -> bool {
        self.pid != caller
    }
}

/// Why the other root is being overwritten (`other.json` `overwriting`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Overwrite {
    /// `copy` or `update`.
    Copy,
    /// `copy --discard-changes`. A copy that finishes it later still says
    /// that the changes were dropped on purpose.
    Discard,
    /// `combine`, whose saved plan counts now ([`crate::combine`]).
    Combine,
}

/// `/var/lib/recab/other.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub schema_version: u32,
    /// The root the record is about: the other root when it was written.
    pub slot: Slot,
    pub holds: Option<Holds>,
    pub serial: Option<u64>,
    /// When the record was written (RFC 3339, UTC).
    pub written: String,
    /// `sha256:<hex>`; `None` when the root could not be read.
    pub fingerprint: Option<String>,
    pub changed_by_hand: bool,
    /// A Recipe write that began and was not recorded as finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writing: Option<Writing>,
    /// The root is half-written: an overwrite began and did not finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwriting: Option<Overwrite>,
    /// `written`, from a recab that keeps a base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<String>,
    /// With this fingerprint the root is what the booted one was copied from,
    /// and no base says so yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub as_copied: bool,
    /// Fields of later recab versions, kept as they are.
    #[serde(flatten)]
    pub rest: serde_json::Map<String, serde_json::Value>,
}

impl Record {
    /// Written by a recab that keeps a base.
    pub fn of_this_recab(&self) -> bool {
        self.recorded.as_ref() == Some(&self.written)
    }
}

pub(crate) fn path(running: &Running) -> PathBuf {
    running.target.state_dir.join(RECORD)
}

/// The record, if there is one for the current other root. A record about
/// the booted root (written before the roots swapped) says nothing about
/// the other root and counts as none.
pub(crate) fn read(running: &Running) -> Result<Option<Record>> {
    Ok(last(running)?.filter(|record| record.slot == running.other()))
}

/// The record, also when it is about the booted root: what the root beside it
/// left while that one ran.
pub(crate) fn last(running: &Running) -> Result<Option<Record>> {
    let file = path(running);
    let Some(text) = target_root::read_optional(&file)? else {
        return Ok(None);
    };
    let record: Record = serde_json::from_str(&text).with_context(|| {
        format!(
            "'{}' is not a record recab can read; remove it (the next copy writes a new one)",
            file.display()
        )
    })?;
    Ok(Some(record))
}

/// A record about the other root, keeping the fields of `before` that
/// recab does not know. `writing` is not set: a new record ends any write.
pub(crate) fn record(
    running: &Running,
    before: Option<&Record>,
    holds: Option<Holds>,
    serial: Option<u64>,
    fingerprint: Option<String>,
    changed_by_hand: bool,
) -> Record {
    let written = crate::time::now();
    Record {
        schema_version: RECORD_SCHEMA_VERSION,
        slot: running.other(),
        holds,
        serial,
        recorded: Some(written.clone()),
        written,
        fingerprint,
        changed_by_hand,
        writing: None,
        overwriting: None,
        as_copied: false,
        rest: before.map(|b| b.rest.clone()).unwrap_or_default(),
    }
}

/// Write `record` (the caller holds the lock) by rename, then check it: the
/// file must read back as written, and the other root at `root` (when the
/// record has a fingerprint) must still have it.
pub(crate) fn write(running: &Running, record: &Record, root: Option<&Path>) -> Result<()> {
    write_with_mark(running, record, root, None)
}

fn write_with_mark(
    running: &Running,
    record: &Record,
    root: Option<&Path>,
    mark: Option<&crate::written::Mark>,
) -> Result<()> {
    let file = path(running);
    let mut text = serde_json::to_vec_pretty(record)?;
    text.push(b'\n');
    target_root::write_durable(&file, &text, Some(0o644))
        .with_context(|| format!("writing '{}'", file.display()))?;
    let back: Record = serde_json::from_str(
        &target_root::read_optional(&file)?
            .with_context(|| format!("'{}' is gone right after it was written", file.display()))?,
    )
    .with_context(|| format!("reading '{}' back", file.display()))?;
    if &back != record {
        return Err(refuse(format!(
            "'{}' reads back different from what recab wrote; check the /var filesystem",
            file.display()
        )));
    }
    if let (Some(recorded), Some(root)) = (&record.fingerprint, root) {
        let unchanged = match mark {
            Some(m) => m.holds(root),
            None => &fingerprint(root)? == recorded,
        };
        if !unchanged {
            return Err(refuse(format!(
                "root {} changed while it was being recorded in '{}'; stop what writes into {} and run the command again",
                record.slot,
                file.display(),
                root.display()
            )));
        }
    }
    Ok(())
}

/// Mark the other root as being overwritten (the caller holds the lock):
/// `holds`, the fingerprint and `writing` are cleared, and so is the hand-change flag,
/// which the guard has passed or `--discard-changes` overrode. A run that
/// stops from here leaves a record that guards nothing; the root is
/// half-written and has no boot entry. What an unfinished `combine` saved is
/// given up, unless this is `combine`. Returns why, with a dropping copy
/// that did not finish taken into account.
pub(crate) fn begin_overwrite(running: &Running, why: Overwrite) -> Result<Overwrite> {
    let before = read(running)?;
    let why = match before.as_ref().and_then(|before| before.overwriting) {
        Some(Overwrite::Discard) if why == Overwrite::Copy => Overwrite::Discard,
        _ => why,
    };
    let mut after = record(running, before.as_ref(), None, None, None, false);
    after.overwriting = Some(why);
    write(running, &after, None)?;
    if why != Overwrite::Combine {
        crate::combine::forget(running)?;
    }
    Ok(why)
}

/// Record that the other root is whole again and holds `holds`, with its
/// fingerprint now, which is returned.
pub(crate) fn record_written(running: &Running, holds: Holds, serial: Option<u64>) -> Result<String> {
    let point = Path::new(crate::other::OTHER_MOUNT);
    let before = read(running)?;
    let mark = crate::written::Mark::take(point);
    let print = fingerprint(point)?;
    let after = record(
        running,
        before.as_ref(),
        Some(holds),
        serial,
        Some(print.clone()),
        false,
    );
    write_with_mark(running, &after, Some(point), mark.as_ref())?;
    Ok(print)
}

/// Record that the booted root became the default, so the other one holds the
/// system that ran before (the caller holds the lock). First what the last
/// record says about the base is settled, because it is gone then.
/// Returns the computed fingerprint so callers can reuse it without re-walking.
pub(crate) fn record_previous(running: &Running) -> Result<Option<String>> {
    crate::base::give_up_outdated(running)?;
    let copied = match crate::base::read(running)? {
        Some(_) => None,
        None => copied_after(running)?,
    };
    let point = running.other_mount()?;
    let mark = point.as_deref().and_then(crate::written::Mark::take);
    let seen = point.as_deref().map(look).transpose()?;
    let fp = seen.as_ref().map(|seen| seen.fingerprint.clone());
    let before = read(running)?;
    let mut after = record(
        running,
        before.as_ref(),
        Some(Holds::Previous),
        None,
        fp.clone(),
        false,
    );
    after.as_copied = matches!((copied, seen), (Some(copied), Some(seen)) if seen.newest < copied);
    write_with_mark(running, &after, point.as_deref(), mark.as_ref())?;
    Ok(fp)
}

/// A moment (seconds, nanoseconds) before which the other root was copied into
/// the booted one and since which it can only have been changed while the
/// booted root ran: known after an update by a recab without a base, from the
/// settings it saved right before the copy. A file of the other root changed
/// before that moment is in the copy; a later change has a later change time.
/// `None` when the record does not say that the booted root is that update,
/// or this start's clock is behind.
fn copied_after(running: &Running) -> Result<Option<(i64, i64)>> {
    use std::os::unix::fs::MetadataExt;
    let Some((last, serial)) = last(running)?.and_then(|last| {
        let serial = last.serial?;
        (last.slot == running.booted && last.holds == Some(Holds::Update) && !last.of_this_recab())
            .then_some((last, serial))
    }) else {
        return Ok(None);
    };
    let root = &running.target.root;
    if last.overwriting.is_some() || crate::base::release(root)? != Some(serial) {
        return Ok(None);
    }
    let changed = |path: &Path| {
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some((meta.ctime(), meta.ctime_nsec()))
    };
    let saved = changed(&crate::settings::before_update(&running.target, serial));
    let applied = changed(&root.join(crate::base::RELEASE_FILE));
    let (Some(saved), Some(applied)) = (saved, applied) else {
        return Ok(None);
    };
    let moment = saved.min(applied);
    Ok(crate::proven::started_at()
        .is_some_and(|started| started > moment)
        .then_some(moment))
}

/// Record that process `pid` begins writing into the other root (the
/// caller holds the lock): the record `before` with `writing` set, or, with
/// no record, one that holds nothing recorded. The time the root was last
/// written stays.
pub(crate) fn set_writing(
    running: &Running,
    before: Option<&Record>,
    pid: u32,
    by: Option<String>,
) -> Result<Record> {
    let mut after = match before {
        Some(before) => before.clone(),
        None => record(running, None, None, None, None, false),
    };
    after.writing = Some(Writing::begin(pid, by));
    write(running, &after, None)?;
    Ok(after)
}

/// The other root's fingerprint: see the module documentation. Paths are
/// visited in byte order; mount points inside the root (another device)
/// are left out with all below them.
pub(crate) fn fingerprint(root: &Path) -> Result<String> {
    Ok(look(root)?.fingerprint)
}

/// One `stat` pass over a root.
struct Seen {
    fingerprint: String,
    /// The latest change time of any node, the root's own folder included.
    newest: (i64, i64),
}

fn look(root: &Path) -> Result<Seen> {
    use std::os::unix::fs::MetadataExt;
    let top = std::fs::File::open(root).with_context(|| format!("opening '{}'", root.display()))?;
    let meta = top.metadata()?;
    let mut hash = Sha256::new();
    let mut newest = (meta.ctime(), meta.ctime_nsec());
    walk(&top, b"", meta.dev(), &mut hash, &mut newest)
        .with_context(|| format!("reading every node of '{}'", root.display()))?;
    Ok(Seen {
        fingerprint: format!("sha256:{:x}", hash.finalize()),
        newest,
    })
}

fn read_dir_names_fd(dir: &std::fs::File) -> Result<Vec<std::ffi::OsString>> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStringExt;
    let dup_fd = unsafe { libc::dup(dir.as_raw_fd()) };
    if dup_fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    unsafe { libc::lseek(dup_fd, 0, libc::SEEK_SET) };
    let dirp = unsafe { libc::fdopendir(dup_fd) };
    if dirp.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(dup_fd) };
        return Err(err.into());
    }
    let mut names = Vec::new();
    loop {
        let entry = unsafe { libc::readdir(dirp) };
        if entry.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        names.push(std::ffi::OsString::from_vec(name.to_vec()));
    }
    unsafe { libc::closedir(dirp) };
    names.sort();
    Ok(names)
}

fn walk(
    dir: &std::fs::File,
    prefix: &[u8],
    device: u64,
    hash: &mut Sha256,
    newest: &mut (i64, i64),
) -> Result<()> {
    crate::stop::check()?;
    let names = read_dir_names_fd(dir)?;
    for name in names {
        let c_name = CString::new(name.as_bytes())?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: the name is NUL terminated; `st` is written on success.
        if unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                c_name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                continue;
            }
            return Err(err.into());
        }
        if st.st_dev != device {
            continue;
        }
        *newest = (*newest).max((st.st_ctime, st.st_ctime_nsec));
        let mut path = prefix.to_vec();
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(name.as_bytes());
        let kind = match st.st_mode & libc::S_IFMT {
            libc::S_IFDIR => b'd',
            libc::S_IFREG => b'f',
            libc::S_IFLNK => b'l',
            libc::S_IFCHR => b'c',
            libc::S_IFBLK => b'b',
            libc::S_IFIFO => b'p',
            _ => b's',
        };
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(&path);
        hash.update([kind]);
        for value in [
            st.st_size as u64,
            st.st_ino,
            st.st_ctime as u64,
            st.st_ctime_nsec as u64,
            u64::from(st.st_mode),
            u64::from(st.st_uid),
            u64::from(st.st_gid),
        ] {
            hash.update(value.to_le_bytes());
        }
        if kind == b'd' {
            // SAFETY: openat with a NUL-terminated name; the result is an
            // error or a new descriptor owned below.
            let fd = unsafe {
                libc::openat(
                    dir.as_raw_fd(),
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let child = unsafe { std::fs::File::from_raw_fd(fd) };
            walk(&child, &path, device, hash, newest)?;
        }
    }
    Ok(())
}

/// The other root's fingerprint where it is mounted, else mounted
/// read-only for this call; `None` when it cannot be mounted (then there is
/// nothing to read and nothing a copy could lose by reading).
pub(crate) fn current_fingerprint(running: &Running) -> Result<Option<String>> {
    if let Some(point) = running.other_mount()? {
        return fingerprint(&point).map(Some);
    }
    let device = crate::other::device(running.record.uuid(running.other()))?;
    let point = Path::new(crate::other::OTHER_MOUNT).with_file_name("guard");
    match crate::other::Mounted::new(&device, &point, "ro,noload,nosuid,nodev,noexec") {
        Ok(mounted) => fingerprint(&mounted.point).map(Some),
        Err(_) => Ok(None),
    }
}

/// What `recab other-check` and `recab other-written` leave recorded.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct OtherRecorded {
    pub schema_version: u32,
    /// The other root.
    pub slot: Slot,
    pub holds: Option<Holds>,
    pub serial: Option<u64>,
    /// When the record was last written.
    pub recorded: Option<String>,
    pub changed_by_hand: bool,
    /// The Recipe write that began and was not recorded as finished
    /// (`other-check` sets it, `other-written` clears it).
    pub writing: Option<Writing>,
    /// The line `other-check` prints when the root was changed by hand, or
    /// when a Recipe write into it was interrupted.
    pub note: Option<String>,
}

fn recorded(running: &Running, record: Option<&Record>, note: Option<String>) -> OtherRecorded {
    OtherRecorded {
        schema_version: 1,
        slot: running.other(),
        holds: record.and_then(|r| r.holds),
        serial: record.and_then(|r| r.serial),
        recorded: record.map(|r| r.written.clone()),
        changed_by_hand: record.is_some_and(|r| r.changed_by_hand),
        writing: record.and_then(|r| r.writing.clone()),
        note,
    }
}

/// `recab other-check`: Recipe runs it before its first write into the
/// other root. Records that process `pid` writes (`writing`; the caller
/// passes `--pid`, else recab's parent process). When the root differs from
/// the record, set the hand-change flag, except when the difference is a
/// Recipe write that was interrupted (`writing` names another process: no
/// other write can run while this one holds the lock) or is the caller's
/// own: that says so and leaves the flag. `by` names the writing command
/// (else the writer's command line from `/proc`).
///
/// Refuses (exit 21) only by the write rule: while the booted root is not
/// the boot default and the other root can be started, the other root is
/// the one that starts if the booted one fails ('recab keep' ends that).
/// The other root's cached checks are removed: a write begins.
pub fn other_check(pid: Option<u32>, by: Option<String>) -> Result<OtherRecorded> {
    require_root("other-check")?;
    let pid = pid.unwrap_or_else(std::os::unix::process::parent_id);
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    crate::proven::require_proven(&running)?;
    crate::proven::forget_health();
    let by = by.or_else(|| command_line(&running, pid));
    let before = read(&running)?;
    let mut note = None;
    let mut after = before.clone();
    if let Some(before) = &before {
        let differs = !before.changed_by_hand
            && match (&before.fingerprint, running.other_mount()?) {
                (Some(recorded_print), Some(point)) => &fingerprint(&point)? != recorded_print,
                _ => false,
            };
        match &before.writing {
            Some(writing) if differs && writing.interrupted(pid) => {
                note = Some(format!(
                    "A Recipe write into root {} was interrupted (started {}); what it wrote stays; this change finishes it first.",
                    before.slot, writing.since
                ));
            }
            // This Recipe's own write, begun earlier, explains the difference.
            Some(_) if differs => {}
            _ if differs => {
                let mut changed = before.clone();
                changed.changed_by_hand = true;
                after = Some(changed);
            }
            _ => {}
        }
        if after.as_ref().is_some_and(|r| r.changed_by_hand) {
            note = Some(format!(
                "Root {} was changed by hand since {}; that change stays, and 'recab copy' does not overwrite it unless you say so",
                before.slot, before.written
            ));
        }
    }
    // The time stays: it is when recab or Recipe last wrote the root.
    let after = set_writing(&running, after.as_ref(), pid, by)?;
    Ok(recorded(&running, Some(&after), note))
}

/// Process `pid`'s command line, its arguments joined by spaces.
fn command_line(running: &Running, pid: u32) -> Option<String> {
    let raw = std::fs::read(running.target.proc_dir.join(pid.to_string()).join("cmdline")).ok()?;
    let words: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|w| !w.is_empty())
        .map(|w| String::from_utf8_lossy(w).into_owned())
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// `recab other-written`: Recipe runs it after its last write into the
/// other root. Records the new fingerprint, clears `writing`, and keeps what
/// the root holds and the hand-change flag.
pub fn other_written() -> Result<OtherRecorded> {
    require_root("other-written")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let before = read(&running)?;
    let point = running.other_mount()?.ok_or_else(|| {
        refuse(format!(
            "root {} is not mounted at {}, so nothing was written into it; run 'recab copy' to make it usable",
            running.other(),
            crate::other::OTHER_MOUNT
        ))
    })?;
    let mark = crate::written::Mark::take(&point);
    let mut after = record(
        &running,
        before.as_ref(),
        before.as_ref().and_then(|r| r.holds),
        before.as_ref().and_then(|r| r.serial),
        Some(fingerprint(&point)?),
        before.as_ref().is_some_and(|r| r.changed_by_hand),
    );
    // Recipe also writes for a release or a combine that is not finished.
    after.overwriting = before.as_ref().and_then(|r| r.overwriting);
    write_with_mark(&running, &after, Some(&point), mark.as_ref())?;
    Ok(recorded(&running, Some(&after), None))
}
