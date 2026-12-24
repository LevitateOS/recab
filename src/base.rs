//! The base: what both roots were right after the last finished copy
//! (`/var/lib/recab/base.json`), with a manifest of every file in each root
//! beside it. What a root is now against what it was then are the changes
//! that root has of its own ([`crate::changes`]); the roots are named by
//! letter, so the base stays valid when they swap.
//!
//! The manifest (`base-<id>.json.zst`, root only) is written first and
//! `base.json`, which names it, last: a cut-off write leaves the old base.
//!
//! recab before 0.4.0 made copies and wrote no base. After an update by such
//! a recab the other root still is what was copied, when nothing was written
//! into it since ([`crate::other_record::Record::as_copied`]): then the base
//! is made from it ([`write_after_update`]). A base from before a copy by
//! such a recab no longer holds ([`read`]).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::ab::Running;
use crate::filesystem::Root;
use crate::inventory::Inventory;
use crate::other_record::{Holds, Record};
use crate::receipt::Versions;
use crate::Slot;

const BASE: &str = "base.json";
const SCHEMA_VERSION: u32 = 1;
/// The release a root holds, as Recipe writes it.
pub(crate) const RELEASE_FILE: &str = "usr/lib/levitate/release.json";
/// The files accounts are in; a program that brings an account changes them.
pub(crate) const ACCOUNT_FILES: &[&str] = &["etc/passwd", "etc/group", "etc/shadow", "etc/gshadow"];

/// `/var/lib/recab/base.json`, readable by everyone. Recipe reads
/// `discarded_before`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Base {
    pub schema_version: u32,
    pub id: String,
    /// When the copy finished (RFC 3339, UTC).
    pub time: String,
    pub packages: Versions,
    /// The serial of the release both roots held.
    pub release: Option<u64>,
    /// Changes made in a root before this moment (seconds since 1970) and
    /// gone from it were dropped on purpose (`recab copy --discard-changes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discarded_before: Option<u64>,
    /// Made after an update by a recab that wrote no base: which recab the
    /// updated root had then ([`program`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// An older recab made a copy since: this says nothing about the roots
    /// any more, and is kept for `discarded_before`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// What both roots held, file by file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Manifest {
    /// The [`Base::id`] it belongs to.
    id: String,
    /// Recipe's receipt, as it was.
    pub receipt: Option<String>,
    /// Each file of [`ACCOUNT_FILES`]: name to a digest of its line.
    pub accounts: Accounts,
    pub roots: BTreeMap<Slot, Inventory>,
}

pub(crate) type Accounts = BTreeMap<String, BTreeMap<String, String>>;

/// The accounts of the root at `root`.
pub(crate) fn accounts(root: &Path) -> Result<Accounts> {
    let root = Root::open(root)?;
    let mut all = Accounts::new();
    for file in ACCOUNT_FILES {
        let text = root.optional_text(Path::new(file))?.unwrap_or_default();
        let lines = text.lines().map(|line| {
            let name = line.split(':').next().unwrap_or_default();
            (name.to_string(), format!("{:x}", Sha256::digest(line)))
        });
        all.insert(file.to_string(), lines.collect());
    }
    Ok(all)
}

/// The serial of the release the root at `root` holds, when it says one.
pub(crate) fn release(root: &Path) -> Result<Option<u64>> {
    let text = Root::open(root)?.optional_text(Path::new(RELEASE_FILE))?;
    Ok(text
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|release| release["serial"].as_u64()))
}

fn manifest_name(id: &str) -> String {
    format!("base-{id}.json.zst")
}

/// The base; `None` when there is none this recab can read, or an older recab
/// made a copy since (the next copy writes one).
pub(crate) fn read(running: &Running) -> Result<Option<Base>> {
    let Some(base) = stored(&running.target.state_dir)?.filter(|base| !base.stale) else {
        return Ok(None);
    };
    let last = crate::other_record::last(running)?;
    Ok((!last.is_some_and(|last| outdated(running, &base, &last))).then_some(base))
}

/// The record `last` is of a recab that writes no base, and that recab may
/// have made a copy after `base`.
fn outdated(running: &Running, base: &Base, last: &Record) -> bool {
    if last.of_this_recab() {
        return false;
    }
    if last.holds != Some(Holds::Previous) {
        return true;
    }
    // It ran the root beside this one and made that the default. A copy of
    // it before that would have replaced the recab in this root.
    last.slot == running.booted && (base.program.is_none() || base.program != program(running))
}

/// Which recab the booted root has: the inode number and change time of its
/// program, which are others once it was replaced.
fn program(running: &Running) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let path = running.target.root.join(crate::RECAB_BIN.trim_start_matches('/'));
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(format!("{}:{}.{}", meta.ino(), meta.ctime(), meta.ctime_nsec()))
}

/// Give a base up that [`read`] no longer takes, before the record that tells
/// so is written over (the caller holds the lock).
pub(crate) fn give_up_outdated(running: &Running) -> Result<()> {
    let state_dir = &running.target.state_dir;
    match stored(state_dir)? {
        Some(base) if !base.stale && read(running)?.is_none() => {
            save(state_dir, &Base { stale: true, ..base })
        }
        _ => Ok(()),
    }
}

fn save(state_dir: &Path, base: &Base) -> Result<()> {
    let mut text = serde_json::to_vec_pretty(base)?;
    text.push(b'\n');
    let path = state_dir.join(BASE);
    target_root::write_durable(&path, &text, Some(0o644))
        .with_context(|| format!("writing '{}'", path.display()))
}

fn stored(state_dir: &Path) -> Result<Option<Base>> {
    let text = target_root::read_optional(&state_dir.join(BASE))?;
    Ok(text
        .and_then(|text| serde_json::from_str::<Base>(&text).ok())
        .filter(|base| base.schema_version == SCHEMA_VERSION))
}

/// The manifest of `base`; `None` when it is gone or damaged, which counts
/// as no base.
pub(crate) fn manifest(state_dir: &Path, base: &Base) -> Result<Option<Manifest>> {
    let path = state_dir.join(manifest_name(&base.id));
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("opening '{}'", path.display())),
    };
    let decoder = zstd::stream::read::Decoder::new(file)?;
    let read = serde_json::from_reader::<_, Manifest>(std::io::BufReader::new(decoder));
    Ok(read.ok().filter(|manifest| manifest.id == base.id))
}

/// A finished copy, for [`write`].
pub(crate) struct Copy<'a> {
    /// The root that was copied, where it can be read.
    pub source: &'a Path,
    pub from: Slot,
    pub from_files: Inventory,
    pub to_files: Inventory,
    /// The copy dropped changes on purpose.
    pub discarded: bool,
}

/// Write the base of the copy an update by an older recab made: the other
/// root, read as `other` and found to be as it was copied. `booted` is the
/// updated root; its files that are still the same keep their identity, so
/// they need not be read again.
pub(crate) fn write_after_update(
    running: &Running,
    booted: &crate::changes::Side,
    other: &crate::changes::Side,
) -> Result<()> {
    let now: std::collections::HashMap<&[u8], &crate::inventory::Node> = booted
        .files
        .entries
        .iter()
        .map(|node| (node.path.as_slice(), node))
        .collect();
    let entries = other.files.entries.iter().map(|copied| {
        let same = now
            .get(copied.path.as_slice())
            .filter(|node| crate::changes::same_in_both(node, copied));
        (*same.unwrap_or(&copied)).clone()
    });
    let to_files = Inventory {
        version: other.files.version,
        entries: entries.collect(),
    };
    let copy = Copy {
        source: &other.root,
        from: other.slot,
        from_files: other.files.clone(),
        to_files,
        discarded: false,
    };
    write_with(&running.target.state_dir, copy, program(running))
}

/// Write the base of `copy` in `state_dir`, by rename as the last step.
pub(crate) fn write(state_dir: &Path, copy: Copy) -> Result<()> {
    write_with(state_dir, copy, None)
}

fn write_with(state_dir: &Path, copy: Copy, program: Option<String>) -> Result<()> {
    let before = stored(state_dir)?;
    let receipt = crate::receipt::text(copy.source)?;
    let time = std::time::SystemTime::now();
    let seconds = time
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let base = Base {
        schema_version: SCHEMA_VERSION,
        id: format!(
            "{}-{}",
            crate::time::digits(time),
            &copy.to_files.digest()?[..8]
        ),
        time: crate::time::rfc3339(time),
        packages: crate::receipt::versions(receipt.as_deref())?,
        release: release(copy.source)?,
        discarded_before: if copy.discarded {
            Some(seconds)
        } else {
            before.and_then(|base| base.discarded_before)
        },
        program,
        stale: false,
    };
    let manifest = Manifest {
        id: base.id.clone(),
        receipt,
        accounts: accounts(copy.source)?,
        roots: BTreeMap::from([
            (copy.from, copy.from_files),
            (copy.from.other(), copy.to_files),
        ]),
    };
    let path = state_dir.join(manifest_name(&base.id));
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3)?;
    serde_json::to_writer(&mut encoder, &manifest)?;
    target_root::write_durable(&path, &encoder.finish()?, Some(0o600))
        .with_context(|| format!("writing '{}'", path.display()))?;
    save(state_dir, &base)?;
    for old in old_manifests(state_dir, &path)? {
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

/// The manifests in `state_dir` other than `keep`.
fn old_manifests(state_dir: &Path, keep: &Path) -> Result<Vec<PathBuf>> {
    let mut old = Vec::new();
    for entry in std::fs::read_dir(state_dir)? {
        let path = entry?.path();
        let name = path.file_name().map(|name| name.to_string_lossy());
        if path != keep && name.is_some_and(|n| n.starts_with("base-") && n.ends_with(".json.zst"))
        {
            old.push(path);
        }
    }
    Ok(old)
}
