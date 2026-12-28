//! Make one root an exact copy of another, in place: only what differs is
//! written, and what the source lacks is removed. The caller holds the recab
//! lock and the destination is not booted. Each root keeps its own fstab and
//! slot marker. Every run compares actual contents again.
use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::error::{refuse, refuse_destination, DestinationCause};
use crate::filesystem::{self, Entry, Root};
use crate::immutable::SLOT_FILES;
use crate::inventory::{digest, extents, Extent, Inventory, KnownFileHash, Node, EXCLUDED};
use crate::Slot;

const RANGE: u64 = 1024 * 1024;

/// What a copy wrote: logical writes, not SSD/controller write amplification.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct SyncReport {
    pub payload_bytes_written: u64,
    pub payload_bytes_compared: u64,
    pub range_writes: u64,
    pub hole_bytes_punched: u64,
    pub files_created: u64,
    pub links_created: u64,
    pub entries_removed: u64,
    pub metadata_updates: u64,
}

#[derive(Debug)]
enum Operation {
    Remove(Vec<u8>),
    Directory(Vec<u8>),
    File(Vec<u8>),
    Link(Vec<u8>),
    Symlink(Vec<u8>),
    Metadata(Vec<u8>),
}
pub(crate) struct Synchronization {
    source: Root,
    destination: Root,
    desired: Inventory,
    observed: Inventory,
    operations: Vec<Operation>,
    slot: Slot,
    partuuid: String,
    other: String,
    boundaries: BTreeSet<Vec<u8>>,
    /// Pre-indexed hardlink groups: leader path -> all member paths in `desired`.
    alias_index: HashMap<Vec<u8>, Vec<Vec<u8>>>,
    /// Verified file hashes from `apply()` / `observed`, consumed by `verify()`
    /// to avoid re-reading files whose `(ino, size, mtime, ctime)` match.
    verified_files: Box<Mutex<HashMap<Vec<u8>, KnownFileHash>>>,
}

/// The scratch name a detached file is written under before its rename.
const TEMPORARY: &str = ".recab-copy";

fn path(bytes: &[u8]) -> &Path {
    Path::new(std::ffi::OsStr::from_bytes(bytes))
}
fn entry(root: &Root, bytes: &[u8]) -> Result<Entry> {
    if bytes.is_empty() {
        root.root_entry()
    } else {
        root.entry(path(bytes), false)
    }
}
fn owned(bytes: &[u8]) -> bool {
    SLOT_FILES.contains(&bytes)
}
fn ranges(node: &Node) -> Vec<Extent> {
    node.extents.clone().unwrap_or_else(|| {
        if node.size == 0 {
            vec![]
        } else {
            vec![Extent {
                offset: 0,
                length: node.size,
            }]
        }
    })
}
fn allocated(node: &Node) -> u64 {
    ranges(node).iter().map(|e| e.length).sum()
}
fn holes(node: &Node) -> Vec<Extent> {
    let mut end = 0;
    let mut holes = Vec::new();
    for e in ranges(node) {
        if e.offset > end {
            holes.push(Extent {
                offset: end,
                length: e.offset - end,
            });
        }
        end = e.offset + e.length;
    }
    if end < node.size {
        holes.push(Extent {
            offset: end,
            length: node.size - end,
        });
    }
    holes
}
fn overlap(a: &Extent, b: &Extent) -> Option<Extent> {
    let start = a.offset.max(b.offset);
    let end = (a.offset + a.length).min(b.offset + b.length);
    (start < end).then_some(Extent {
        offset: start,
        length: end.saturating_sub(start),
    })
}
fn depth(p: &[u8]) -> usize {
    p.iter().filter(|c| **c == b'/').count()
}
fn same_metadata(a: &Node, b: &Node) -> bool {
    a.kind == b.kind
        && a.mode == b.mode
        && a.uid == b.uid
        && a.gid == b.gid
        && a.modified == b.modified
        && a.modified_ns == b.modified_ns
        && a.xattrs == b.xattrs
}
fn has_holes_to_punch(wanted: &Node, old: &Node) -> bool {
    old.kind == "file"
        && holes(wanted)
            .iter()
            .any(|h| ranges(old).iter().any(|e| overlap(h, e).is_some()))
}
fn metadata_matches(node: &Node, entry: &Entry) -> Result<bool> {
    let Some(m) = entry.metadata()? else {
        return Ok(false);
    };
    Ok(m.mode() & 0o7777 == node.mode
        && m.uid() == node.uid
        && m.gid() == node.gid
        && m.mtime() == node.modified
        && m.mtime_nsec() == node.modified_ns
        && filesystem::xattrs(&entry.path())? == node.xattrs)
}
/// Give `entry` the owner, mode, attributes and time of `node`.
pub(crate) fn metadata(node: &Node, entry: &Entry, report: &mut SyncReport) -> Result<()> {
    if metadata_matches(node, entry)? {
        return Ok(());
    }
    let m = entry.metadata()?.context("metadata target disappeared")?;
    if m.uid() != node.uid || m.gid() != node.gid {
        std::os::unix::fs::lchown(entry.path(), Some(node.uid), Some(node.gid))?;
    }
    if node.kind != "link" {
        use std::os::unix::fs::FileTypeExt;
        let m2 = entry.metadata()?.context("metadata target disappeared")?;
        if m2.file_type().is_symlink() {
            anyhow::bail!("refusing to chmod symlink '{}'", entry.path().display());
        }
        if m2.mode() & 0o7777 != node.mode {
            let cpath = std::ffi::CString::new(entry.path().as_os_str().as_bytes())?;
            if m2.is_file() || m2.is_dir() || m2.file_type().is_fifo() {
                let mut flags =
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
                if m2.is_dir() {
                    flags |= libc::O_DIRECTORY;
                }
                // SAFETY: cpath is a valid NUL-terminated path; fd is closed before returning.
                let fd = unsafe { libc::open(cpath.as_ptr(), flags) };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error()).with_context(|| {
                        format!("opening '{}' for chmod", entry.path().display())
                    });
                }
                // SAFETY: fd is open and owned by this scope.
                let rc = unsafe { libc::fchmod(fd, node.mode) };
                let err = (rc != 0).then(std::io::Error::last_os_error);
                unsafe { libc::close(fd) };
                if let Some(err) = err {
                    return Err(err)
                        .with_context(|| format!("fchmod '{}'", entry.path().display()));
                }
            } else {
                // SAFETY: cpath is a valid NUL-terminated path; non-symlink special node verified above.
                let rc = unsafe {
                    libc::fchmodat(
                        libc::AT_FDCWD,
                        cpath.as_ptr(),
                        node.mode,
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if rc != 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EOPNOTSUPP) {
                        fs::set_permissions(entry.path(), fs::Permissions::from_mode(node.mode))?;
                    } else {
                        return Err(err)
                            .with_context(|| format!("chmod '{}'", entry.path().display()));
                    }
                }
            }
        }
    }
    // Ownership and content changes can clear capabilities. Restore xattrs last.
    filesystem::set_xattrs(&entry.path(), &node.xattrs)?;
    let name = std::ffi::CString::new(entry.path().as_os_str().as_bytes())?;
    let times = [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT,
        },
        libc::timespec {
            tv_sec: node.modified,
            tv_nsec: node.modified_ns,
        },
    ];
    if unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            name.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error()).context("restoring system modification time");
    }
    report.metadata_updates += 1;
    Ok(())
}

/// `bytes` (fstab or the slot marker) as the destination root `slot` (its
/// PARTUUID `uuid`, the other root's `other`) has it.
fn materialized(
    source: &Root,
    bytes: &[u8],
    slot: Slot,
    uuid: &str,
    other: &str,
) -> Result<Vec<u8>> {
    let text = source
        .optional_text(path(bytes))?
        .context("slot identity file is missing")?;
    if text.len() > RANGE as usize {
        return Err(refuse("slot identity file exceeds 1 MiB"));
    }
    Ok(if bytes == b"etc/fstab" {
        crate::fstab::for_slot(&text, &crate::fstab::root_spec(uuid)?, "ext4")?.into_bytes()
    } else {
        let fields = text.split_whitespace().collect::<Vec<_>>();
        let state = fields
            .get(1)
            .ok_or_else(|| refuse("the slot marker does not name the shared /var"))?;
        crate::immutable::slot_marker(slot, state, other).into_bytes()
    })
}

/// The booted root's side of a copy: checked and with the destination's
/// own files already worked out. Nothing here touches the destination.
pub(crate) struct Prepared {
    source: std::path::PathBuf,
    desired: Inventory,
    boundaries: BTreeSet<Vec<u8>>,
    slot: Slot,
    partuuid: String,
    other: String,
}

impl Prepared {
    /// The mount points left out of the copy.
    pub fn boundaries(&self) -> &BTreeSet<Vec<u8>> {
        &self.boundaries
    }

    /// Whether the booted root fits a new, empty filesystem the size of the
    /// one mounted at `destination` (a new filesystem on that partition has
    /// the same size): the blocks and inodes of everything the copy writes,
    /// counted as in [`Synchronization::plan`]'s check with nothing to
    /// reuse, against that filesystem's blocks and inodes, the reserved ones
    /// left out.
    pub fn fits_new_filesystem(&self, destination: &Path) -> Result<Fit> {
        let root = File::open(destination)
            .with_context(|| format!("opening '{}'", destination.display()))?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: fstatvfs fills the buffer for an open descriptor.
        if unsafe { libc::fstatvfs(root.as_raw_fd(), &mut stat) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let block = stat.f_frsize.max(1);
        let round = |bytes: u64| bytes.saturating_add(block - 1) / block * block;
        let mut bytes = 0u64;
        let mut inodes = 0u64;
        for node in &self.desired.entries {
            if node.hardlink.is_some() || node.path.is_empty() {
                continue;
            }
            inodes += 1;
            if node.kind == "file" {
                bytes = bytes.saturating_add(round(allocated(node)));
            }
            bytes = bytes.saturating_add(round(
                node.xattrs
                    .iter()
                    .map(|(k, v)| (k.len() + v.len()) as u64)
                    .sum(),
            ));
        }
        bytes = bytes
            .saturating_add(inodes.saturating_mul(block))
            .saturating_add(16 * 1024);
        // ext4 reports its blocks without its own metadata; the blocks only
        // root may use are left out, as the in-place check leaves them out.
        let reserved = stat.f_bfree.saturating_sub(stat.f_bavail);
        let room_bytes = stat.f_blocks.saturating_sub(reserved).saturating_mul(block);
        // The first inodes of an ext4 filesystem are its own.
        let room_inodes = stat
            .f_files
            .saturating_sub(stat.f_ffree.saturating_sub(stat.f_favail))
            .saturating_sub(16);
        Ok(Fit {
            fits: bytes <= room_bytes && inodes <= room_inodes,
            bytes,
            inodes,
            room_bytes,
            room_inodes,
        })
    }
}

/// What [`Prepared::fits_new_filesystem`] found.
pub(crate) struct Fit {
    pub fits: bool,
    pub bytes: u64,
    pub inodes: u64,
    pub room_bytes: u64,
    pub room_inodes: u64,
}

/// The destination as read: its root and what it holds.
pub(crate) struct Observed {
    root: Root,
    inventory: Inventory,
}

impl Observed {
    pub fn inventory(&self) -> &Inventory {
        &self.inventory
    }
}

impl Synchronization {
    /// Check the source (read as `desired`, without `boundaries`) for a copy
    /// into root `slot` (PARTUUID `uuid`; `other`: the source root's
    /// PARTUUID) and work out that root's own fstab and slot marker.
    pub fn prepare(
        source: &Path,
        mut desired: Inventory,
        boundaries: BTreeSet<Vec<u8>>,
        slot: Slot,
        uuid: &str,
        other: &str,
    ) -> Result<Prepared> {
        let source_root = Root::open(source)?;
        for node in &desired.entries {
            if path(&node.path)
                .components()
                .any(|c| c.as_os_str() == TEMPORARY)
            {
                return Err(refuse("the source uses recab's scratch name"));
            }
            if owned(&node.path)
                && (node.kind != "file"
                    || node.hardlink.is_some()
                    || desired
                        .entries
                        .iter()
                        .any(|n| n.hardlink.as_ref() == Some(&node.path)))
            {
                return Err(refuse(
                    "slot identity files must be independent regular files",
                ));
            }
        }
        for node in &mut desired.entries {
            if owned(&node.path) {
                let bytes = materialized(&source_root, &node.path, slot, uuid, other)?;
                node.content = Some(digest(&bytes));
                node.size = bytes.len() as u64;
                node.extents = Some(if bytes.is_empty() {
                    vec![]
                } else {
                    vec![Extent {
                        offset: 0,
                        length: bytes.len() as u64,
                    }]
                });
            }
        }
        Ok(Prepared {
            source: source.to_path_buf(),
            desired,
            boundaries,
            slot,
            partuuid: uuid.into(),
            other: other.into(),
        })
    }

    /// Read the destination. An error here is not always about the
    /// destination (a stop asked meanwhile, a file that changed while it was
    /// read): [`filesystem::damaged`] tells.
    pub fn observe(destination: &Path, boundaries: &BTreeSet<Vec<u8>>) -> Result<Observed> {
        Ok(Observed {
            root: Root::open(destination)?,
            inventory: Inventory::capture(destination, boundaries)?,
        })
    }

    /// Plan the copy of `prepared` into the destination as `observed`,
    /// checking it fits. Changes nothing.
    pub fn plan(prepared: &Prepared, observed: Observed) -> Result<Self> {
        let source_root = Root::open(&prepared.source)?;
        let desired = prepared.desired.clone();
        let Observed {
            root: destination_root,
            inventory: observed,
        } = observed;
        let source_meta = source_root.root_entry()?.metadata()?.unwrap();
        let destination_meta = destination_root.root_entry()?.metadata()?.unwrap();
        if (source_meta.dev(), source_meta.ino())
            == (destination_meta.dev(), destination_meta.ino())
        {
            return Err(refuse("source and destination identify the same root"));
        }
        let wanted: BTreeMap<_, _> = desired
            .entries
            .iter()
            .map(|n| (n.path.clone(), n))
            .collect();
        let actual: BTreeMap<_, _> = observed
            .entries
            .iter()
            .map(|n| (n.path.clone(), n))
            .collect();
        let mut removals = observed
            .entries
            .iter()
            .filter(|n| {
                !n.path.is_empty() && wanted.get(&n.path).is_none_or(|want| want.kind != n.kind)
            })
            .map(|n| n.path.clone())
            .collect::<Vec<_>>();
        // An excluded real directory was not traversed; never recursively erase it
        // to turn it into a symlink, even when the desired source has that link.
        for node in &desired.entries {
            if !node.path.contains(&b'/')
                && EXCLUDED.contains(&node.path.as_slice())
                && destination_root
                    .metadata(path(&node.path))?
                    .is_some_and(|m| m.is_dir())
                && node.kind != "dir"
            {
                return Err(refuse_destination(
                    DestinationCause::Contents,
                    format!(
                        "'{}' is a folder in the other root, where the booted root has a link or file",
                        path(&node.path).display()
                    ),
                ));
            }
        }
        removals.sort_by(|a, b| depth(b).cmp(&depth(a)).then(b.cmp(a)));
        let mut operations = removals
            .into_iter()
            .map(Operation::Remove)
            .collect::<Vec<_>>();
        // Directories first, including empty placeholders for excluded mount roots.
        for node in desired.entries.iter().filter(|n| n.kind == "dir") {
            if actual.get(&node.path).is_none_or(|old| old.kind != "dir") {
                operations.push(Operation::Directory(node.path.clone()));
            }
        }
        for name in EXCLUDED.iter().filter(|n| **n != b"lost+found") {
            if source_root
                .metadata(path(name))?
                .is_some_and(|m| m.is_dir())
            {
                if destination_root
                    .metadata(path(name))?
                    .is_some_and(|m| !m.is_dir())
                {
                    return Err(refuse_destination(
                        DestinationCause::Contents,
                        format!(
                            "'{}' is a mount point folder in the booted root, but not a folder in the other root",
                            path(name).display()
                        ),
                    ));
                }
                if destination_root.metadata(path(name))?.is_none() {
                    operations.push(Operation::Directory(name.to_vec()));
                }
            }
        }
        // Mount points below either root are boundaries: the folder is kept,
        // nothing below it is read, copied or removed.
        let mut boundaries = prepared
            .boundaries
            .iter()
            .filter(|b| {
                let first = b.split(|c| *c == b'/').next().unwrap_or_default();
                !EXCLUDED.contains(&first)
                    && !prepared
                        .boundaries
                        .iter()
                        .any(|a| a != *b && b.starts_with(a) && b.get(a.len()) == Some(&b'/'))
            })
            .collect::<Vec<_>>();
        boundaries.sort_by_key(|b| depth(b));
        for name in boundaries {
            let source_dir = matches!(source_root.metadata(path(name)), Ok(Some(m)) if m.is_dir());
            let parent_wanted = path(name).parent().is_none_or(|p| {
                p.as_os_str().is_empty() || wanted.contains_key(p.as_os_str().as_bytes())
            });
            if !source_dir || !parent_wanted {
                continue;
            }
            match destination_root.metadata(path(name)) {
                Ok(Some(m)) if !m.is_dir() => {
                    return Err(refuse_destination(
                        DestinationCause::Contents,
                        format!(
                            "'{}' is a mount point in the booted root, but not a folder in the other root",
                            path(name).display()
                        ),
                    ));
                }
                Ok(Some(_)) => {}
                _ => operations.push(Operation::Directory(name.to_vec())),
            }
        }
        let mut patched = BTreeSet::new();
        for node in &desired.entries {
            let old = actual.get(&node.path);
            match node.kind.as_str() {
                "file"
                    if node.hardlink.is_none()
                        && old.is_none_or(|old| {
                            old.kind != "file"
                                || old.content != node.content
                                || old.size != node.size
                                || old.hardlink != node.hardlink
                                || !same_metadata(old, node)
                                || has_holes_to_punch(node, old)
                        }) =>
                {
                    operations.push(Operation::File(node.path.clone()));
                    patched.insert(node.path.clone());
                }
                "link"
                    if node.hardlink.is_none()
                        && old.is_none_or(|old| {
                            old.kind != "link"
                                || old.link != node.link
                                || old.hardlink != node.hardlink
                                || !same_metadata(old, node)
                        }) =>
                {
                    operations.push(Operation::Symlink(node.path.clone()));
                    patched.insert(node.path.clone());
                }
                _ => {}
            }
        }
        for node in desired.entries.iter().filter(|n| n.hardlink.is_some()) {
            if actual
                .get(&node.path)
                .is_none_or(|old| old.kind != "file" || old.hardlink != node.hardlink)
                || patched.contains(node.hardlink.as_ref().unwrap())
            {
                operations.push(Operation::Link(node.path.clone()));
                patched.insert(node.path.clone());
            }
        }
        let mut parents = BTreeSet::new();
        for op in &operations {
            let p = match op {
                Operation::Remove(p)
                | Operation::Directory(p)
                | Operation::File(p)
                | Operation::Symlink(p)
                | Operation::Link(p)
                | Operation::Metadata(p) => p,
            };
            if let Some(parent) = path(p).parent() {
                parents.insert(parent.as_os_str().as_bytes().to_vec());
            }
        }
        // Only record actual changes and affected parents, not every unchanged
        // file in the system. This also bounds journal writes on equal roots.
        for node in desired.entries.iter().rev() {
            if actual
                .get(&node.path)
                .is_none_or(|old| !same_metadata(old, node))
                || patched.contains(&node.path)
                || (node.kind == "dir" && parents.contains(&node.path))
            {
                operations.push(Operation::Metadata(node.path.clone()));
            }
        }
        let mut alias_index: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
        for node in &desired.entries {
            if let Some(leader) = &node.hardlink {
                alias_index
                    .entry(leader.clone())
                    .or_insert_with(|| vec![leader.clone()])
                    .push(node.path.clone());
            }
        }
        let result = Self {
            source: source_root,
            destination: destination_root,
            desired,
            observed,
            operations,
            slot: prepared.slot,
            partuuid: prepared.partuuid.clone(),
            other: prepared.other.clone(),
            boundaries: prepared.boundaries.clone(),
            alias_index,
            verified_files: Box::new(Mutex::new(HashMap::new())),
        };
        result.capacity()?;
        Ok(result)
    }

    fn capacity(&self) -> Result<()> {
        let actual: BTreeMap<_, _> = self
            .observed
            .entries
            .iter()
            .map(|n| (n.path.clone(), n))
            .collect();
        let root_entry = self.destination.root_entry()?;
        let root_file = File::open(root_entry.path())?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatvfs(root_file.as_raw_fd(), &mut stat) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let block = stat.f_frsize.max(1);
        let round = |bytes: u64| bytes.saturating_add(block - 1) / block * block;
        let mut bytes = 0u64;
        let mut inodes = 0u64;
        for node in self
            .desired
            .entries
            .iter()
            .filter(|n| n.kind == "file" && n.hardlink.is_none())
        {
            let old = actual.get(&node.path).filter(|old| old.kind == "file");
            let different =
                old.is_none_or(|old| old.content != node.content || old.size != node.size);
            let sparse = old.is_some_and(|old| {
                holes(node)
                    .iter()
                    .any(|h| ranges(old).iter().any(|e| overlap(h, e).is_some()))
            });
            let meta_differs = old.is_none_or(|old| !same_metadata(old, node));
            // Fast path: untouched identical file needs zero extra blocks/inodes.
            if let Some(old) = old {
                if !different && !sparse && !meta_differs && old.hardlink == node.hardlink {
                    continue;
                }
            }
            let existing = if actual.contains_key(&node.path) {
                self.destination.metadata(path(&node.path))?
            } else {
                None
            };
            let detach = match &existing {
                Some(m) if m.is_file() && !self.safe_aliases(node, m)? => {
                    different
                        || sparse
                        || meta_differs
                        || old.is_some_and(|old| old.hardlink != node.hardlink)
                }
                _ => false,
            };
            if old.is_none() || detach {
                bytes = bytes.saturating_add(round(allocated(node)));
                inodes += 1;
            } else if different {
                for range in ranges(node) {
                    let reused = old
                        .map(|old| {
                            ranges(old)
                                .iter()
                                .filter_map(|e| overlap(&range, e))
                                .map(|e| e.length)
                                .sum::<u64>()
                        })
                        .unwrap_or(0);
                    bytes = bytes.saturating_add(round(range.length.saturating_sub(reused)));
                }
            }
            if meta_differs {
                bytes = bytes.saturating_add(round(
                    node.xattrs
                        .iter()
                        .map(|(k, v)| (k.len() + v.len()) as u64)
                        .sum(),
                ));
            }
        }
        inodes += self
            .operations
            .iter()
            .filter(|op| matches!(op, Operation::Directory(_) | Operation::Symlink(_)))
            .count() as u64;
        // Bounded directory/identity scratch, not another expanded root tree.
        bytes = bytes
            .saturating_add(inodes.saturating_mul(block))
            .saturating_add(16 * 1024);
        // Deletions run first. Credit only inodes whose complete link set is
        // removed; an excluded/cache alias retains both the inode and its data.
        let mut groups: BTreeMap<(u64, u64), (u64, u64, u64)> = BTreeMap::new();
        let mut freed_bytes = 0u64;
        let mut freed_inodes = 0u64;
        for op in &self.operations {
            if let Operation::Remove(p) = op {
                let m = entry(&self.destination, p)?
                    .metadata()?
                    .context("deletion target disappeared")?;
                if m.is_dir() {
                    freed_inodes += 1;
                    freed_bytes += m.blocks() * 512;
                } else {
                    let g = groups.entry((m.dev(), m.ino())).or_insert((
                        m.nlink(),
                        m.blocks() * 512,
                        0,
                    ));
                    g.2 += 1;
                }
            }
        }
        for (_, (links, blocks, count)) in groups {
            if links == count {
                freed_bytes += blocks;
                freed_inodes += 1;
            }
        }
        if bytes
            > stat
                .f_bavail
                .saturating_mul(block)
                .saturating_add(freed_bytes)
            || inodes > stat.f_favail.saturating_add(freed_inodes)
        {
            return Err(refuse_destination(
                DestinationCause::Space,
                format!(
                    "the copy needs up to {bytes} free bytes and {inodes} inodes in the other root, which has {} bytes and {} inodes free",
                    stat.f_bavail.saturating_mul(block),
                    stat.f_favail
                ),
            ));
        }
        Ok(())
    }

    fn safe_aliases(&self, node: &Node, m: &fs::Metadata) -> Result<bool> {
        if m.nlink() == 1 {
            return Ok(true);
        }
        let mut count = 0;
        let single = [node.path.clone()];
        let members = self
            .alias_index
            .get(&node.path)
            .map(Vec::as_slice)
            .unwrap_or(&single);
        for member_path in members {
            let alias = match self.destination.metadata(path(member_path)) {
                Err(error)
                    if error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                        matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP))
                    }) =>
                {
                    None
                }
                result => result?,
            };
            if let Some(alias) = alias {
                if alias.ino() == m.ino() && alias.dev() == m.dev() {
                    count += 1;
                }
            }
        }
        Ok(count == m.nlink())
    }

    fn file(
        &self,
        node: &Node,
        old: Option<&Node>,
        wanted: &mut [u8],
        present: &mut [u8],
        report: &mut SyncReport,
    ) -> Result<()> {
        let target = entry(&self.destination, &node.path)?;
        let m = target.metadata()?;
        let data_differs = old.is_none_or(|old| {
            old.kind != "file" || old.content != node.content || old.size != node.size
        });
        let hole_change = old.is_some_and(|old| {
            holes(node)
                .iter()
                .any(|h| ranges(old).iter().any(|data| overlap(h, data).is_some()))
        });
        let meta_differs = !metadata_matches(node, &target)?;
        let detach = match &m {
            Some(m) if !self.safe_aliases(node, m)? => {
                data_differs
                    || hole_change
                    || meta_differs
                    || old.is_some_and(|old| old.hardlink != node.hardlink)
            }
            _ => false,
        };
        if !data_differs && !hole_change && !detach {
            return Ok(());
        }
        let temporary_path = path(&node.path).with_file_name(TEMPORARY);
        let write_target = if detach {
            self.destination.entry(&temporary_path, false)?
        } else {
            entry(&self.destination, &node.path)?
        };
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .mode(0o600);
        if detach || m.is_none() {
            options.create_new(true);
        }
        let mut output = options.open(write_target.path())?;
        if !output.metadata()?.is_file() {
            return Err(refuse_destination(
                DestinationCause::Contents,
                format!(
                    "'{}' in the other root is not a regular file, so it cannot be written",
                    path(&node.path).display()
                ),
            ));
        }
        let fresh = detach || m.is_none();
        if fresh {
            report.files_created += 1;
        }
        if output.metadata()?.len() != node.size {
            output.set_len(node.size)?;
        }
        let allocated_now = extents(&output, node.size)?.unwrap_or_else(|| {
            vec![Extent {
                offset: 0,
                length: node.size,
            }]
        });
        for hole in holes(node) {
            for allocation in &allocated_now {
                if let Some(punch) = overlap(&hole, allocation) {
                    if unsafe {
                        libc::fallocate(
                            output.as_raw_fd(),
                            libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                            punch.offset as i64,
                            punch.length as i64,
                        )
                    } != 0
                    {
                        return Err(std::io::Error::last_os_error())
                            .context("preserving sparse holes");
                    }
                    report.hole_bytes_punched += punch.length;
                }
            }
        }
        trait Input: Read + Seek {}
        impl<T: Read + Seek> Input for T {}
        let mut input: Box<dyn Input> = if owned(&node.path) {
            Box::new(std::io::Cursor::new(materialized(
                &self.source,
                &node.path,
                self.slot,
                &self.partuuid,
                &self.other,
            )?))
        } else {
            Box::new(entry(&self.source, &node.path)?.open()?)
        };
        for extent in ranges(node) {
            let mut offset = extent.offset;
            let end = extent.offset + extent.length;
            while offset < end {
                let length = (end - offset).min(RANGE - offset % RANGE) as usize;
                input.seek(SeekFrom::Start(offset))?;
                input.read_exact(&mut wanted[..length])?;
                if fresh {
                    output.seek(SeekFrom::Start(offset))?;
                    output.write_all(&wanted[..length])?;
                    report.payload_bytes_written += length as u64;
                    report.range_writes += 1;
                } else {
                    output.seek(SeekFrom::Start(offset))?;
                    output.read_exact(&mut present[..length])?;
                    report.payload_bytes_compared += length as u64;
                    if wanted[..length] != present[..length] {
                        output.seek(SeekFrom::Start(offset))?;
                        output.write_all(&wanted[..length])?;
                        report.payload_bytes_written += length as u64;
                        report.range_writes += 1;
                    }
                }
                offset += length as u64;
            }
        }
        // No per-file fsync here: durability comes from the syncfs at the end of apply().
        if detach {
            fs::rename(write_target.path(), target.path())?;
        }
        Ok(())
    }

    /// Parallel single-pass fresh copy when the destination root is empty
    /// (only `/` exists — e.g. `recab init`, `recab copy --fresh`, or after
    /// `mkfs.ext4`). Copies regular files across `min(cpus, 8)` workers with
    /// in-flight SHA-256 verification and inline fd metadata restoration.
    fn apply_fresh(&self, wanted: &BTreeMap<&[u8], &Node>) -> Result<SyncReport> {
        let mut report = SyncReport::default();
        let mut file_ops: Vec<&Node> = Vec::new();
        let mut symlink_ops: Vec<&[u8]> = Vec::new();
        let mut link_ops: Vec<&[u8]> = Vec::new();
        let mut dir_and_link_meta_ops: Vec<&[u8]> = Vec::new();

        // 1. Create all directories top-down first (sequential, parent-before-child).
        for op in &self.operations {
            match op {
                Operation::Directory(p) => {
                    crate::stop::check()?;
                    let e = entry(&self.destination, p)?;
                    if e.metadata()?.is_none() {
                        fs::create_dir(e.path())?;
                        report.files_created += 1;
                        if !wanted.contains_key(p.as_slice()) {
                            let mode = self
                                .source
                                .metadata(path(p))?
                                .context("mount root disappeared")?
                                .mode()
                                & 0o7777;
                            fs::set_permissions(e.path(), fs::Permissions::from_mode(mode))?;
                        }
                    }
                }
                Operation::File(p) => file_ops.push(wanted[p.as_slice()]),
                Operation::Symlink(p) => symlink_ops.push(p.as_slice()),
                Operation::Link(p) => link_ops.push(p.as_slice()),
                Operation::Metadata(p) => {
                    let node = wanted[p.as_slice()];
                    if node.kind != "file" || node.hardlink.is_some() {
                        dir_and_link_meta_ops.push(p.as_slice());
                    }
                }
                Operation::Remove(_) => {}
            }
        }

        // 2. Copy all regular files in parallel (LPT size-sorted).
        if !file_ops.is_empty() {
            file_ops.sort_unstable_by_key(|n| std::cmp::Reverse(n.size));
            let workers = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, 8)
                .min(file_ops.len());
            let next_idx = AtomicUsize::new(0);
            let failed = AtomicBool::new(false);
            let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);
            let bytes_written = AtomicU64::new(0);
            let range_writes = AtomicU64::new(0);
            let files_created = AtomicU64::new(0);
            let metadata_updates = AtomicU64::new(0);
            let verified_batch: Mutex<Vec<(Vec<u8>, KnownFileHash)>> =
                Mutex::new(Vec::with_capacity(file_ops.len()));

            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let file_ops = &file_ops;
                    let next_idx = &next_idx;
                    let failed = &failed;
                    let first_err = &first_err;
                    let bytes_written = &bytes_written;
                    let range_writes = &range_writes;
                    let files_created = &files_created;
                    let metadata_updates = &metadata_updates;
                    let verified_batch = &verified_batch;
                    scope.spawn(move || {
                        let mut buf = vec![0u8; RANGE as usize];
                        let mut local_verified = Vec::new();
                        while !failed.load(Ordering::Relaxed) {
                            let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                            if idx >= file_ops.len() {
                                break;
                            }
                            let node = file_ops[idx];
                            match self.copy_fresh_file(node, &mut buf) {
                                Ok((written, ranges_cnt, known)) => {
                                    bytes_written.fetch_add(written, Ordering::Relaxed);
                                    range_writes.fetch_add(ranges_cnt, Ordering::Relaxed);
                                    files_created.fetch_add(1, Ordering::Relaxed);
                                    metadata_updates.fetch_add(1, Ordering::Relaxed);
                                    if let Some(k) = known {
                                        local_verified.push((node.path.clone(), k));
                                    }
                                }
                                Err(err) => {
                                    failed.store(true, Ordering::Relaxed);
                                    let mut g =
                                        first_err.lock().unwrap_or_else(|e| e.into_inner());
                                    if g.is_none() {
                                        *g = Some(err.context(format!(
                                            "copying '{}'",
                                            path(&node.path).display()
                                        )));
                                    }
                                    break;
                                }
                            }
                        }
                        if !local_verified.is_empty() {
                            verified_batch
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .extend(local_verified);
                        }
                    });
                }
            });

            if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
                return Err(err);
            }
            report.payload_bytes_written += bytes_written.load(Ordering::Relaxed);
            report.range_writes += range_writes.load(Ordering::Relaxed);
            report.files_created += files_created.load(Ordering::Relaxed);
            report.metadata_updates += metadata_updates.load(Ordering::Relaxed);

            let mut vf = self.verified_files.lock().unwrap_or_else(|e| e.into_inner());
            for (p, k) in verified_batch.into_inner().unwrap_or_else(|e| e.into_inner()) {
                vf.insert(p, k);
            }
        }

        // 3. Create symlinks and hardlinks.
        for p in symlink_ops {
            crate::stop::check()?;
            let node = wanted[p];
            let e = entry(&self.destination, p)?;
            std::os::unix::fs::symlink(
                std::ffi::OsStr::from_bytes(
                    node.link.as_deref().context("symlink target missing")?,
                ),
                e.path(),
            )?;
            report.links_created += 1;
        }
        let mut linked_aliases: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        for p in link_ops {
            crate::stop::check()?;
            let node = wanted[p];
            let leader_path = node.hardlink.as_ref().unwrap();
            let target = entry(&self.destination, p)?;
            let leader = entry(&self.destination, leader_path)?;
            fs::hard_link(leader.path(), target.path())?;
            report.links_created += 1;
            linked_aliases.push((p.to_vec(), leader_path.clone()));
        }

        // 4. Restore metadata on symlinks and directories (bottom-up).
        for p in dir_and_link_meta_ops {
            crate::stop::check()?;
            metadata(wanted[p], &entry(&self.destination, p)?, &mut report)?;
        }

        self.refresh_hardlink_known(wanted, &linked_aliases)?;
        filesystem::flush(&self.destination)?;
        Ok(report)
    }

    fn refresh_hardlink_known(
        &self,
        wanted: &BTreeMap<&[u8], &Node>,
        linked_aliases: &[(Vec<u8>, Vec<u8>)],
    ) -> Result<()> {
        if linked_aliases.is_empty() {
            return Ok(());
        }
        let mut vf = self.verified_files.lock().unwrap_or_else(|e| e.into_inner());
        let mut refreshed: BTreeMap<Vec<u8>, KnownFileHash> = BTreeMap::new();
        for (_, leader_path) in linked_aliases {
            if refreshed.contains_key(leader_path) || owned(leader_path) {
                continue;
            }
            let content = vf
                .get(leader_path)
                .map(|k| k.content.clone())
                .or_else(|| {
                    wanted
                        .get(leader_path.as_slice())
                        .and_then(|n| n.content.clone())
                });
            if let Some(content) = content {
                if let Some(st) = entry(&self.destination, leader_path)?.metadata()? {
                    let updated = KnownFileHash {
                        ino: st.ino(),
                        size: st.len(),
                        mtime: st.mtime(),
                        mtime_ns: st.mtime_nsec(),
                        ctime: st.ctime(),
                        ctime_nsec: st.ctime_nsec(),
                        content,
                    };
                    vf.insert(leader_path.clone(), updated.clone());
                    refreshed.insert(leader_path.clone(), updated);
                }
            }
        }
        for (alias, leader_path) in linked_aliases {
            if !owned(alias) {
                if let Some(known) = refreshed.get(leader_path) {
                    vf.insert(alias.clone(), known.clone());
                }
            }
        }
        Ok(())
    }

    fn copy_fresh_file(
        &self,
        node: &Node,
        buf: &mut [u8],
    ) -> Result<(u64, u64, Option<KnownFileHash>)> {
        crate::stop::check()?;
        let write_target = entry(&self.destination, &node.path)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .mode(0o600)
            .open(write_target.path())?;

        if node.size > 0 {
            output.set_len(node.size)?;
        }

        let is_slot = owned(&node.path);
        let mut hasher = Sha256::new();
        let mut hash_pos = 0u64;
        let mut written_bytes = 0u64;
        let mut range_cnt = 0u64;
        let zero_chunk = [0u8; 64 * 1024];

        let feed_zeros = |hasher: &mut Sha256, mut remaining: u64| {
            while remaining > 0 {
                let take = remaining.min(zero_chunk.len() as u64) as usize;
                hasher.update(&zero_chunk[..take]);
                remaining -= take as u64;
            }
        };

        if is_slot {
            let bytes = materialized(
                &self.source,
                &node.path,
                self.slot,
                &self.partuuid,
                &self.other,
            )?;
            if !bytes.is_empty() {
                output.write_all(&bytes)?;
                hasher.update(&bytes);
                written_bytes += bytes.len() as u64;
                range_cnt += 1;
            }
        } else {
            let mut input = entry(&self.source, &node.path)?.open()?;
            for extent in ranges(node) {
                if extent.offset > hash_pos {
                    feed_zeros(&mut hasher, extent.offset - hash_pos);
                    hash_pos = extent.offset;
                }
                let mut offset = extent.offset;
                let end = extent.offset + extent.length;
                if offset > 0 {
                    input.seek(SeekFrom::Start(offset))?;
                    output.seek(SeekFrom::Start(offset))?;
                }
                while offset < end {
                    let length = (end - offset).min(buf.len() as u64) as usize;
                    input.read_exact(&mut buf[..length])?;
                    output.write_all(&buf[..length])?;
                    hasher.update(&buf[..length]);
                    offset += length as u64;
                    hash_pos = offset;
                    written_bytes += length as u64;
                    range_cnt += 1;
                }
            }
            if node.size > hash_pos {
                feed_zeros(&mut hasher, node.size - hash_pos);
            }
        }

        let written_digest = format!("{:x}", hasher.finalize());
        if let Some(expected) = node.content.as_deref() {
            if written_digest != expected {
                return Err(refuse(format!(
                    "source file '{}' changed while copying",
                    path(&node.path).display()
                )));
            }
        }

        // Apply ownership, mode, xattrs, and mtime inline on the open fd.
        // Order: fchown -> fchmod -> fsetxattr -> futimens (fchown clears caps & setuid).
        let fd = output.as_raw_fd();
        if unsafe { libc::fchown(fd, node.uid, node.gid) } != 0 {
            return Err(std::io::Error::last_os_error()).context("setting file owner");
        }
        if unsafe { libc::fchmod(fd, node.mode as libc::mode_t) } != 0 {
            return Err(std::io::Error::last_os_error()).context("setting file mode");
        }
        if !node.xattrs.is_empty() {
            filesystem::set_xattrs_fd(fd, &node.xattrs)?;
        }
        let times = [
            libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_OMIT,
            },
            libc::timespec {
                tv_sec: node.modified,
                tv_nsec: node.modified_ns,
            },
        ];
        if unsafe { libc::futimens(fd, times.as_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error()).context("setting file mtime");
        }

        let known = if !is_slot {
            let st = output.metadata()?;
            Some(KnownFileHash {
                ino: st.ino(),
                size: st.len(),
                mtime: st.mtime(),
                mtime_ns: st.mtime_nsec(),
                ctime: st.ctime(),
                ctime_nsec: st.ctime_nsec(),
                content: written_digest,
            })
        } else {
            None
        };
        Ok((written_bytes, range_cnt, known))
    }

    pub fn apply(&self) -> Result<SyncReport> {
        let wanted: BTreeMap<_, _> = self
            .desired
            .entries
            .iter()
            .map(|n| (n.path.as_slice(), n))
            .collect();
        // Fast path: empty destination root (only `/` observed) uses parallel
        // single-pass copy with in-flight SHA-256 verification.
        if self.observed.entries.len() == 1
            && !self
                .operations
                .iter()
                .any(|op| matches!(op, Operation::Remove(_)))
        {
            return self.apply_fresh(&wanted);
        }

        let actual: BTreeMap<_, _> = self
            .observed
            .entries
            .iter()
            .map(|n| (n.path.as_slice(), n))
            .collect();
        let mut touched_files: BTreeSet<&[u8]> = BTreeSet::new();
        for op in &self.operations {
            if let Operation::File(p) | Operation::Remove(p) | Operation::Link(p) = op {
                touched_files.insert(p.as_slice());
            }
        }
        {
            let mut vf = self.verified_files.lock().unwrap_or_else(|e| e.into_inner());
            for node in &self.observed.entries {
                if node.kind == "file"
                    && !owned(&node.path)
                    && !touched_files.contains(node.path.as_slice())
                {
                    if let Some(content) = &node.content {
                        vf.insert(
                            node.path.clone(),
                            KnownFileHash {
                                ino: node.ino,
                                size: node.size,
                                mtime: node.modified,
                                mtime_ns: node.modified_ns,
                                ctime: node.ctime,
                                ctime_nsec: node.ctime_nsec,
                                content: content.clone(),
                            },
                        );
                    }
                }
            }
        }

        let mut report = SyncReport::default();
        let mut wanted_buf = vec![0u8; RANGE as usize];
        let mut present_buf = vec![0u8; RANGE as usize];
        let mut removed = false;
        let mut linked_aliases: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        for op in &self.operations {
            // A stop asked mid-copy takes effect at the next operation; the
            // boot files after the sync hold no check, so a stop asked there
            // finishes the copy instead.
            crate::stop::check()?;
            if removed && !matches!(op, Operation::Remove(_)) {
                // Make reclaimed blocks/inodes available before allocation.
                filesystem::flush(&self.destination)?;
                removed = false;
            }
            (|| -> Result<()> {
                match op {
                    Operation::Remove(p) => {
                        let e = entry(&self.destination, p)?;
                        if let Some(m) = e.metadata()? {
                            if m.is_dir() {
                                fs::remove_dir(e.path())?;
                            } else {
                                fs::remove_file(e.path())?;
                            }
                            report.entries_removed += 1;
                            removed = true;
                        }
                    }
                    Operation::Directory(p) => {
                        let e = entry(&self.destination, p)?;
                        if e.metadata()?.is_none() {
                            fs::create_dir(e.path())?;
                            report.files_created += 1;
                            if !wanted.contains_key(p.as_slice()) {
                                let mode = self
                                    .source
                                    .metadata(path(p))?
                                    .context("mount root disappeared")?
                                    .mode()
                                    & 0o7777;
                                fs::set_permissions(e.path(), fs::Permissions::from_mode(mode))?;
                            }
                        }
                        let m = e.metadata()?.unwrap();
                        if !m.is_dir() {
                            return Err(refuse_destination(
                                DestinationCause::Contents,
                                format!(
                                    "'{}' in the other root is not a folder, so it cannot hold the booted root's folder",
                                    path(p).display()
                                ),
                            ));
                        }
                    }
                    Operation::File(p) => self.file(
                        wanted[p.as_slice()],
                        actual.get(p.as_slice()).copied(),
                        &mut wanted_buf,
                        &mut present_buf,
                        &mut report,
                    )?,
                    Operation::Symlink(p) => {
                        let node = wanted[p.as_slice()];
                        let e = entry(&self.destination, p)?;
                        let detach = match e.metadata()? {
                            Some(m) if !self.safe_aliases(node, &m)? => {
                                !metadata_matches(node, &e)?
                                    || actual
                                        .get(p.as_slice())
                                        .is_some_and(|old| old.hardlink != node.hardlink)
                            }
                            _ => false,
                        };
                        if detach
                            || fs::read_link(e.path())
                                .ok()
                                .as_ref()
                                .map(|p| p.as_os_str().as_bytes())
                                != node.link.as_deref()
                        {
                            remove_leaf(&e)?;
                            std::os::unix::fs::symlink(
                                std::ffi::OsStr::from_bytes(
                                    node.link.as_deref().context("symlink target missing")?,
                                ),
                                e.path(),
                            )?;
                            report.links_created += 1;
                        }
                    }
                    Operation::Link(p) => {
                        let node = wanted[p.as_slice()];
                        let leader_path = node.hardlink.as_ref().unwrap();
                        let target = entry(&self.destination, p)?;
                        let leader = entry(&self.destination, leader_path)?;
                        let a = leader.metadata()?.context("hardlink leader missing")?;
                        if !target
                            .metadata()?
                            .is_some_and(|b| a.ino() == b.ino() && a.dev() == b.dev())
                        {
                            remove_leaf(&target)?;
                            fs::hard_link(leader.path(), target.path())?;
                            report.links_created += 1;
                            linked_aliases.push((p.clone(), leader_path.clone()));
                        }
                    }
                    Operation::Metadata(p) => metadata(
                        wanted[p.as_slice()],
                        &entry(&self.destination, p)?,
                        &mut report,
                    )?,
                }
                Ok(())
            })()
            .with_context(|| format!("applying synchronization operation {op:?}"))?;
        }
        self.refresh_hardlink_known(&wanted, &linked_aliases)?;
        filesystem::flush(&self.destination)?;
        Ok(report)
    }

    /// Read the finished copy again and check that it is the booted root;
    /// what was read is returned.
    pub fn verify(&self, destination: &Path) -> Result<Inventory> {
        let known = self.verified_files.lock().unwrap_or_else(|e| e.into_inner());
        let known_ref = (!known.is_empty()).then_some(&*known);
        let copy = Inventory::capture_with_known(destination, &self.boundaries, known_ref)?;
        if copy.digest()? != self.desired.digest()? {
            return Err(refuse("the copy does not match the booted root"));
        }
        Ok(copy)
    }
}

fn remove_leaf(entry: &Entry) -> Result<()> {
    match entry.metadata()? {
        Some(m) if m.is_dir() => Err(refuse_destination(
            DestinationCause::Contents,
            "a file or link of the copy is a folder in the other root",
        )),
        Some(_) => {
            fs::remove_file(entry.path())?;
            Ok(())
        }
        None => Ok(()),
    }
}
