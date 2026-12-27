//! What a system root holds, file by file: metadata and content digests,
//! never file bodies. `copy` and `compare` read both roots this way.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::error::{refuse, refuse_destination, DestinationCause};
use crate::filesystem::{self, Root};
use crate::immutable::SLOT_FILES;

/// Top-level folders that are not part of a root: shared, runtime or
/// mount points. Neither `copy` nor `compare` goes into them.
pub(crate) const EXCLUDED: &[&[u8]] = &[
    b"boot",
    b"var",
    b"home",
    b"root",
    b"proc",
    b"sys",
    b"dev",
    b"run",
    b"tmp",
    b"lost+found",
];

/// Pre-verified file identity and content hash, used to skip redundant disk
/// re-reads during post-apply verification when inode + size + mtime + ctime
/// are unchanged.
#[derive(Debug, Clone)]
pub(crate) struct KnownFileHash {
    pub(crate) ino: u64,
    pub(crate) size: u64,
    pub(crate) mtime: i64,
    pub(crate) mtime_ns: i64,
    pub(crate) ctime: i64,
    pub(crate) ctime_nsec: i64,
    pub(crate) content: String,
}

impl KnownFileHash {
    /// `node` has the identity this was recorded with, so
    /// [`Inventory::capture_with_known`] did not read it.
    pub(crate) fn matches(&self, node: &Node) -> bool {
        self.ino == node.ino
            && self.size == node.size
            && self.mtime == node.modified
            && self.mtime_ns == node.modified_ns
            && self.ctime == node.ctime
            && self.ctime_nsec == node.ctime_nsec
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Extent {
    pub(crate) offset: u64,
    pub(crate) length: u64,
}
/// One file, folder or link. Kept in the last copy's manifest
/// ([`crate::base`]), without `extents`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Node {
    #[serde(with = "text::bytes")]
    pub(crate) path: Vec<u8>,
    pub(crate) kind: String,
    pub(crate) mode: u32,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) size: u64,
    pub(crate) modified: i64,
    pub(crate) modified_ns: i64,
    #[serde(
        with = "text::pairs",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub(crate) xattrs: Vec<(Vec<u8>, Vec<u8>)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) normalized: Option<String>,
    #[serde(
        with = "text::optional",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) link: Option<Vec<u8>>,
    #[serde(
        with = "text::optional",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) hardlink: Option<Vec<u8>>,
    #[serde(skip)]
    pub(crate) extents: Option<Vec<Extent>>,
    pub(crate) ino: u64,
    pub(crate) ctime: i64,
    pub(crate) ctime_nsec: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Inventory {
    pub(crate) version: u32,
    pub(crate) entries: Vec<Node>,
}

/// Bytes that are nearly always UTF-8 (paths, link targets, attributes) as
/// JSON strings; anything else as `\0x` and its hex digits.
mod text {
    use serde::{de, Deserialize, Deserializer, Serialize, Serializer};

    const HEX: &str = "\0x";

    fn encode(bytes: &[u8]) -> String {
        match std::str::from_utf8(bytes) {
            Ok(text) if !text.starts_with(HEX) => text.to_string(),
            _ => bytes
                .iter()
                .fold(HEX.to_string(), |text, byte| text + &format!("{byte:02x}")),
        }
    }

    fn decode<E: de::Error>(text: String) -> Result<Vec<u8>, E> {
        let Some(hex) = text.strip_prefix(HEX) else {
            return Ok(text.into_bytes());
        };
        hex.as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
            .collect::<Option<_>>()
            .ok_or_else(|| E::custom("bytes that are not hex digits"))
    }

    pub mod bytes {
        use super::*;
        pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&encode(bytes))
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
            decode(String::deserialize(d)?)
        }
    }

    pub mod optional {
        use super::*;
        pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
            bytes.as_deref().map(encode).serialize(s)
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
            Option::<String>::deserialize(d)?.map(decode).transpose()
        }
    }

    pub mod pairs {
        use super::*;
        type Pairs = Vec<(Vec<u8>, Vec<u8>)>;

        pub fn serialize<S: Serializer>(
            pairs: &[(Vec<u8>, Vec<u8>)],
            s: S,
        ) -> Result<S::Ok, S::Error> {
            s.collect_seq(pairs.iter().map(|(name, value)| (encode(name), encode(value))))
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Pairs, D::Error> {
            Vec::<(String, String)>::deserialize(d)?
                .into_iter()
                .map(|(name, value)| Ok((decode(name)?, decode(value)?)))
                .collect()
        }
    }
}

impl Inventory {
    /// The content hash of every file, by path, for a later
    /// [`Inventory::capture_with_known`] of the same root.
    pub(crate) fn known(&self) -> HashMap<Vec<u8>, KnownFileHash> {
        self.entries
            .iter()
            .filter(|node| node.kind == "file")
            .filter_map(|node| {
                Some((
                    node.path.clone(),
                    KnownFileHash {
                        ino: node.ino,
                        size: node.size,
                        mtime: node.modified,
                        mtime_ns: node.modified_ns,
                        ctime: node.ctime,
                        ctime_nsec: node.ctime_nsec,
                        content: node.content.clone()?,
                    },
                ))
            })
            .collect()
    }

    /// Everything `path` holds, its own files (fstab, slot marker) with
    /// their root-specific parts left out of the comparable digest.
    /// Paths in `boundaries` (mount points, see
    /// [`crate::filesystem::boundaries`]) are left out with all below them.
    pub fn capture(path: &Path, boundaries: &BTreeSet<Vec<u8>>) -> Result<Self> {
        Self::capture_with_known(path, boundaries, None)
    }

    /// Like [`Inventory::capture`], but reuses already-verified content hashes
    /// from `known` for regular non-slot files whose `(ino, size, mtime, ctime)`
    /// match what is on disk.
    pub(crate) fn capture_with_known(
        path: &Path,
        boundaries: &BTreeSet<Vec<u8>>,
        known: Option<&HashMap<Vec<u8>, KnownFileHash>>,
    ) -> Result<Self> {
        let root = Root::open(path)?;
        let root_dir = root.root_dir()?;
        let entry = root.root_entry()?;
        let metadata = entry.metadata()?.context("system root disappeared")?;
        let mut entries = vec![Node {
            path: Vec::new(),
            kind: "dir".into(),
            mode: metadata.mode() & 0o7777,
            uid: metadata.uid(),
            gid: metadata.gid(),
            size: 0,
            modified: metadata.mtime(),
            modified_ns: metadata.mtime_nsec(),
            xattrs: filesystem::xattrs(&entry.path())?,
            content: None,
            normalized: None,
            link: None,
            hardlink: None,
            extents: None,
            ino: metadata.ino(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        }];
        let mut links = BTreeMap::new();
        let mut pending: Vec<PendingFile> = Vec::new();
        scan_dir(
            &root,
            &root_dir,
            Path::new(""),
            root.device()?,
            boundaries,
            known,
            &mut links,
            &mut pending,
            &mut entries,
        )?;
        // Hash the regular files in parallel, grouped by inode so
        // hardlinked names still hash once. Work-stealing with LPT size
        // ordering avoids tail latency on large files.
        if !pending.is_empty() {
            let mut unique: Vec<(PathBuf, u64, u64, i64, i64)> = Vec::new();
            let mut slots: BTreeMap<(u64, u64), usize> = BTreeMap::new();
            for file in &pending {
                if let Entry::Vacant(slot) = slots.entry((file.dev, file.ino)) {
                    slot.insert(unique.len());
                    unique.push((
                        file.relative.clone(),
                        file.len,
                        file.ino,
                        file.ctime,
                        file.ctime_nsec,
                    ));
                }
            }
            // Sort work indices by descending file size for balanced work-stealing.
            let mut order: Vec<usize> = (0..unique.len()).collect();
            order.sort_unstable_by_key(|&i| std::cmp::Reverse(unique[i].1));

            let workers = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, 16)
                .min(unique.len());
            let next_idx = AtomicUsize::new(0);
            let failed = AtomicBool::new(false);
            let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);
            let results: Vec<Mutex<Option<Hashed>>> =
                (0..unique.len()).map(|_| Mutex::new(None)).collect();

            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let root_path = path.to_owned();
                    let unique = &unique;
                    let order = &order;
                    let next_idx = &next_idx;
                    let failed = &failed;
                    let first_err = &first_err;
                    let results = &results;
                    scope.spawn(move || {
                        let root = match Root::open(&root_path) {
                            Ok(r) => r,
                            Err(err) => {
                                failed.store(true, Ordering::Relaxed);
                                let mut g = first_err.lock().unwrap_or_else(|e| e.into_inner());
                                if g.is_none() {
                                    *g = Some(err);
                                }
                                return;
                            }
                        };
                        let mut buf = vec![0u8; 1024 * 1024];
                        while !failed.load(Ordering::Relaxed) {
                            let pos = next_idx.fetch_add(1, Ordering::Relaxed);
                            if pos >= order.len() {
                                break;
                            }
                            let idx = order[pos];
                            let (relative, len, ino, ctime, ctime_nsec) = &unique[idx];
                            let res = (|| -> Result<Hashed> {
                                crate::stop::check()?;
                                let entry = root.entry(relative, false)?;
                                let mut input = entry.open()?;
                                let content = hash_reader_buf(&mut input, &mut buf)?;
                                let file_extents = extents(&input, *len)?;
                                let after = root.metadata(relative)?.ok_or_else(|| {
                                    refuse(format!(
                                        "system changed during inventory at '{}'",
                                        relative.display()
                                    ))
                                })?;
                                if after.ino() != *ino
                                    || after.ctime() != *ctime
                                    || after.ctime_nsec() != *ctime_nsec
                                {
                                    return Err(refuse(format!(
                                        "system changed during inventory at '{}'",
                                        relative.display()
                                    )));
                                }
                                Ok((content, file_extents))
                            })();
                            match res {
                                Ok(hashed) => {
                                    *results[idx].lock().unwrap_or_else(|e| e.into_inner()) =
                                        Some(hashed);
                                }
                                Err(err) => {
                                    failed.store(true, Ordering::Relaxed);
                                    let mut g =
                                        first_err.lock().unwrap_or_else(|e| e.into_inner());
                                    if g.is_none() {
                                        *g = Some(err);
                                    }
                                    break;
                                }
                            }
                        }
                    });
                }
            });

            if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
                return Err(err);
            }
            let hashed: Vec<Hashed> = results
                .into_iter()
                .map(|slot| {
                    slot.into_inner()
                        .unwrap_or_else(|e| e.into_inner())
                        .ok_or_else(|| refuse("inventory hashing worker stopped"))
                })
                .collect::<Result<Vec<_>>>()?;

            for file in &pending {
                let (content, file_extents) = &hashed[slots[&(file.dev, file.ino)]];
                entries[file.index].content = Some(content.clone());
                entries[file.index].extents = file_extents.clone();
            }
        }
        Ok(Self {
            version: 1,
            entries,
        })
    }

    /// Streaming canonical digest over the inventory without cloning or JSON
    /// serialization. Slot files (fstab, slot marker) use their normalized
    /// content digest and zeroed timestamps/sizes.
    pub fn digest(&self) -> Result<String> {
        let mut h = Sha256::new();
        h.update(self.version.to_le_bytes());
        h.update((self.entries.len() as u64).to_le_bytes());
        for node in &self.entries {
            let is_slot = SLOT_FILES.contains(&node.path.as_slice());
            hash_bytes(&mut h, &node.path);
            hash_bytes(&mut h, node.kind.as_bytes());
            h.update(node.mode.to_le_bytes());
            h.update(node.uid.to_le_bytes());
            h.update(node.gid.to_le_bytes());
            h.update((if is_slot { 0u64 } else { node.size }).to_le_bytes());
            h.update((if is_slot { 0i64 } else { node.modified }).to_le_bytes());
            h.update((if is_slot { 0i64 } else { node.modified_ns }).to_le_bytes());
            h.update((node.xattrs.len() as u64).to_le_bytes());
            for (k, v) in &node.xattrs {
                hash_bytes(&mut h, k);
                hash_bytes(&mut h, v);
            }
            let content = node.normalized.as_deref().or(node.content.as_deref());
            hash_opt_bytes(&mut h, content.map(str::as_bytes));
            hash_opt_bytes(&mut h, node.link.as_deref());
            hash_opt_bytes(&mut h, node.hardlink.as_deref());
        }
        Ok(format!("{:x}", h.finalize()))
    }
}

fn hash_bytes(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

fn hash_opt_bytes(h: &mut Sha256, bytes: Option<&[u8]>) {
    match bytes {
        Some(b) => {
            h.update([1u8]);
            hash_bytes(h, b);
        }
        None => h.update([0u8]),
    }
}

/// What the post-pass in [`Inventory::capture`] reads of one inode: the
/// content digest, and where its data lies on the disk.
type Hashed = (String, Option<Vec<Extent>>);

/// A regular file whose hashing the serial walk deferred to the parallel
/// post-pass in [`Inventory::capture`]: where its node will sit, and the
/// identity its post-hash re-check compares against.
struct PendingFile {
    index: usize,
    relative: PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    ctime: i64,
    ctime_nsec: i64,
}

#[allow(clippy::too_many_arguments)]
fn scan_dir(
    root: &Root,
    dir: &fs::File,
    relative: &Path,
    device: u64,
    boundaries: &BTreeSet<Vec<u8>>,
    known: Option<&HashMap<Vec<u8>, KnownFileHash>>,
    links: &mut BTreeMap<(u64, u64), Vec<u8>>,
    pending: &mut Vec<PendingFile>,
    entries: &mut Vec<Node>,
) -> Result<()> {
    // A stop asked while reading takes effect at the next folder, before
    // anything is written: reading changes neither root.
    crate::stop::check()?;
    for name in filesystem::names_in(dir)? {
        let path = relative.join(&name);
        let path_bytes = path.as_os_str().as_bytes();
        if boundaries.contains(path_bytes) {
            continue;
        }
        let st = filesystem::stat_at(dir, &name)?
            .ok_or_else(|| refuse("system changed during inventory"))?;
        let ftype = st.st_mode & libc::S_IFMT;
        let directory = ftype == libc::S_IFDIR;
        let is_file = ftype == libc::S_IFREG;
        let is_link = ftype == libc::S_IFLNK;

        if relative.as_os_str().is_empty() && directory && EXCLUDED.contains(&name.as_bytes()) {
            continue;
        }
        if st.st_dev != device {
            return Err(refuse(format!(
                "unexpected mounted filesystem under '{}'",
                path.display()
            )));
        }
        let kind = if directory {
            "dir"
        } else if is_file {
            "file"
        } else if is_link {
            "link"
        } else {
            // In the other root, a new filesystem removes it.
            return Err(refuse_destination(
                DestinationCause::Contents,
                format!("unsupported special system file '{}'", path.display()),
            ));
        };
        let file_size = if directory { 0 } else { st.st_size as u64 };
        let mut node = Node {
            path: path_bytes.to_vec(),
            kind: kind.into(),
            mode: st.st_mode & 0o7777,
            uid: st.st_uid,
            gid: st.st_gid,
            size: file_size,
            modified: st.st_mtime,
            modified_ns: st.st_mtime_nsec,
            xattrs: filesystem::xattrs_at(dir, &name)?,
            content: None,
            normalized: None,
            link: None,
            hardlink: None,
            extents: None,
            ino: st.st_ino,
            ctime: st.st_ctime,
            ctime_nsec: st.st_ctime_nsec,
        };
        if is_file {
            if path != Path::new("etc/fstab")
                && path != Path::new(recinit::installed::IMMUTABLE_CONFIG)
            {
                if let Some(hit) = known
                    .and_then(|k| k.get(path_bytes))
                    .filter(|k| k.matches(&node))
                {
                    node.content = Some(hit.content.clone());
                    // Where a file with holes has its data is not known from
                    // before, and a copy keeps the holes.
                    if (st.st_blocks as u64) * 512 < file_size {
                        let input = filesystem::open_file_at(dir, &name)?;
                        node.extents = extents(&input, file_size)?;
                    }
                } else {
                    // Hashed in capture's parallel post-pass (grouped by inode
                    // there, so hardlinked names still hash once); the link
                    // map below still records which name is the leader.
                    pending.push(PendingFile {
                        index: entries.len(),
                        relative: path.clone(),
                        dev: st.st_dev,
                        ino: st.st_ino,
                        len: file_size,
                        ctime: st.st_ctime,
                        ctime_nsec: st.st_ctime_nsec,
                    });
                }
            } else {
                // The slot files: hashed here, their normalized form needs
                // the text now.
                let mut input = filesystem::open_file_at(dir, &name)?;
                node.content = Some(hash_reader(&mut input)?);
                node.extents = extents(&input, file_size)?;
            }
            if path == Path::new("etc/fstab") {
                let text = root
                    .optional_text(&path)?
                    .context("fstab disappeared during inventory")?;
                let normalized = crate::fstab::normalized(&text);
                node.normalized = Some(digest(normalized.as_bytes()));
            } else if path == Path::new(recinit::installed::IMMUTABLE_CONFIG) {
                let text = root
                    .optional_text(&path)?
                    .context("the slot marker disappeared")?;
                let fields = text.split_whitespace().collect::<Vec<_>>();
                node.normalized = fields
                    .get(1)
                    .map(|state| digest(format!("<slot> {state} <other>").as_bytes()));
            }
        } else if is_link {
            node.link = Some(filesystem::read_link_at(dir, &name)?);
        }
        if !directory && st.st_nlink > 1 {
            if let Some(first) = links.get(&(st.st_dev, st.st_ino)) {
                node.hardlink = Some(first.clone());
            } else {
                links.insert((st.st_dev, st.st_ino), node.path.clone());
            }
        }
        entries.push(node);
        if directory {
            let child_dir = filesystem::open_dir_at(dir, &name)?;
            scan_dir(
                root,
                &child_dir,
                &path,
                device,
                boundaries,
                known,
                links,
                pending,
                entries,
            )?;
        }
        let after = filesystem::stat_at(dir, &name)?
            .ok_or_else(|| refuse("system changed during inventory"))?;
        if st.st_ino != after.st_ino
            || st.st_ctime != after.st_ctime
            || st.st_ctime_nsec != after.st_ctime_nsec
        {
            return Err(refuse(format!(
                "system changed during inventory at '{}'",
                path.display()
            )));
        }
    }
    Ok(())
}
pub(crate) fn extents(file: &fs::File, size: u64) -> Result<Option<Vec<Extent>>> {
    let mut ranges = Vec::new();
    let mut offset = 0u64;
    while offset < size {
        let start = unsafe { libc::lseek(file.as_raw_fd(), offset as i64, libc::SEEK_DATA) };
        if start < 0 {
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ENXIO) => break,
                Some(libc::EINVAL | libc::ENOTSUP) => return Ok(None),
                _ => return Err(std::io::Error::last_os_error().into()),
            }
        }
        let end = unsafe { libc::lseek(file.as_raw_fd(), start, libc::SEEK_HOLE) };
        if end < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if end <= start {
            return Err(refuse("invalid sparse extent from system filesystem"));
        }
        offset = (end as u64).min(size);
        ranges.push(Extent {
            offset: start as u64,
            length: offset - start as u64,
        });
    }
    Ok(Some(ranges))
}
pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub(crate) fn hash_reader(input: &mut impl Read) -> Result<String> {
    let mut buffer = [0u8; 128 * 1024];
    hash_reader_buf(input, &mut buffer)
}
pub(crate) fn hash_reader_buf(input: &mut impl Read, buffer: &mut [u8]) -> Result<String> {
    let mut hash = Sha256::new();
    loop {
        let n = input.read(buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
