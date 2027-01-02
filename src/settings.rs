//! The computer's settings in `/etc` (REQ-8): one overlay upper on the
//! shared `/var`, mounted on `/etc` by the installed initramfs and shared by
//! both roots. The upper is never changed while it is mounted, so recab
//! changes it only through requests the next boot applies
//! (`recab settings reset`, `recab settings restore`), and reads it to say
//! which settings hide what a root ships. `recab update` saves a faithful
//! copy of it before it writes the other root (`before-<serial>`), and
//! `recab settings save` saves one when asked (`saved-<UTC time>`).
//!
//! The names are recinit's (`recinit::installed`), which the initramfs uses.

use anyhow::{Context, Result};
use recinit::installed::{
    SETTINGS_ACCOUNT_FILES, SETTINGS_DIR, SETTINGS_FILE, SETTINGS_LOCKED, SETTINGS_MOVED_LIST,
    SETTINGS_REQUESTS, SETTINGS_SAVED_PREFIX, SETTINGS_SAVE_POINT_PREFIX, SETTINGS_SET_ASIDE_DIR,
    SETTINGS_TEMPORARY, SETTINGS_UPPER,
};
use serde::Serialize;
use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::ab::Running;
use crate::error::refuse;
use crate::filesystem::Root;
use crate::target::{require_root, Target};

/// Set-aside folders `recab started` keeps.
const SET_ASIDE_KEPT: usize = 5;
/// Saved uppers `recab update` keeps.
const SAVED_KEPT: usize = 2;
/// Save points `recab settings save` keeps.
const SAVE_POINTS_KEPT: usize = 5;
/// The name a saved upper is written under before its rename.
const SAVING_PREFIX: &str = ".saving-";
/// The account lock of glibc's `lckpwdf`, which shadow-utils' tools take
/// (LevitateOS); held while the account files are copied. busybox's tools
/// (AcornOS) do not look at it: see [`ACCOUNT_EDIT_FILES`].
const ACCOUNT_LOCK: &str = "etc/.pwd.lock";
/// How long recab waits for the account lock (as `lckpwdf` does).
const ACCOUNT_LOCK_WAIT: Duration = Duration::from_secs(15);
/// The account files busybox's tools (passwd, adduser, addgroup, deluser)
/// rewrite through `/etc/<file>+`, created with `O_EXCL`: while recab holds
/// these names, none of them can change the file. Taken in this order.
const ACCOUNT_EDIT_FILES: [&str; 4] = ["group", "gshadow", "passwd", "shadow"];
/// How long recab waits for one `<file>+` name (busybox keeps it for the
/// moment of one write).
const ACCOUNT_EDIT_WAIT: Duration = Duration::from_secs(3);

/// The settings folder of the system `target` looks at.
pub(crate) fn dir(target: &Target) -> PathBuf {
    target.root.join(SETTINGS_DIR)
}

/// The stored upper.
pub(crate) fn upper(target: &Target) -> PathBuf {
    dir(target).join(SETTINGS_UPPER)
}

/// What the last boot set aside (`recab status`): the newest folder in
/// `set-aside/`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct SetAside {
    /// The boot that set these paths aside.
    pub boot_id: String,
    /// That boot is the running one.
    pub this_boot: bool,
    pub folder: String,
    /// The paths moved, relative to /etc, in the order they were moved
    /// (`upper` for a whole upper moved away by a restore).
    pub paths: Vec<String>,
    /// The set-aside fstab, when the boot set one aside.
    pub fstab: Option<String>,
}

/// A copy of the upper `recab update` saved (`before-<serial>`).
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Saved {
    pub name: String,
    pub serial: u64,
    pub path: String,
}

/// A copy of the upper `recab settings save` saved (`saved-<UTC time>`).
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct SavePoint {
    pub name: String,
    pub path: String,
    /// When it was saved (RFC 3339, UTC), from its name.
    pub saved_at: String,
}

/// The settings facts `recab status` shows.
pub(crate) struct State {
    pub settings: Option<String>,
    pub reason: Option<String>,
    pub set_aside: Option<SetAside>,
    pub saved: Vec<Saved>,
    pub save_points: Vec<SavePoint>,
    pub requests: Vec<String>,
}

/// This boot's settings word and its second line, from the initramfs.
fn settings_word() -> Result<(Option<String>, Option<String>)> {
    let Some(text) = target_root::read_optional(Path::new(SETTINGS_FILE))? else {
        return Ok((None, None));
    };
    let mut lines = text.lines().map(str::trim);
    let word = lines.next().filter(|w| !w.is_empty()).map(str::to_string);
    let reason = lines.next().filter(|r| !r.is_empty()).map(str::to_string);
    Ok((word, reason))
}

/// The folders directly in `dir`, with their modification times; none when
/// `dir` does not exist.
fn folders(dir: &Path) -> Result<Vec<(String, std::time::SystemTime)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(anyhow::Error::from(err).context(format!("reading '{}'", dir.display())))
        }
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                found.push((name.to_string(), meta.modified()?));
            }
        }
    }
    Ok(found)
}

/// The saved uppers (`before-<serial>`), newest serial first.
pub(crate) fn saved(target: &Target) -> Result<Vec<Saved>> {
    let dir = dir(target);
    let mut saved = folders(&dir)?
        .into_iter()
        .filter_map(|(name, _)| {
            let serial = name
                .strip_prefix(SETTINGS_SAVED_PREFIX)
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))?
                .parse()
                .ok()?;
            Some(Saved {
                path: dir.join(&name).display().to_string(),
                name,
                serial,
            })
        })
        .collect::<Vec<_>>();
    saved.sort_by_key(|a| std::cmp::Reverse(a.serial));
    Ok(saved)
}

/// When a save point called `name` was saved (RFC 3339); `None` when `name`
/// is not a save point's.
fn save_point_time(name: &str) -> Option<String> {
    let t = name
        .strip_prefix(SETTINGS_SAVE_POINT_PREFIX)
        .filter(|t| t.len() == 14 && t.bytes().all(|b| b.is_ascii_digit()))?;
    Some(format!(
        "{}-{}-{}T{}:{}:{}Z",
        &t[..4],
        &t[4..6],
        &t[6..8],
        &t[8..10],
        &t[10..12],
        &t[12..]
    ))
}

/// The save points (`saved-<UTC time>`), newest first.
pub(crate) fn save_points(target: &Target) -> Result<Vec<SavePoint>> {
    let dir = dir(target);
    let mut points = folders(&dir)?
        .into_iter()
        .filter_map(|(name, _)| {
            Some(SavePoint {
                saved_at: save_point_time(&name)?,
                path: dir.join(&name).display().to_string(),
                name,
            })
        })
        .collect::<Vec<_>>();
    points.sort_by(|a, b| b.name.cmp(&a.name));
    Ok(points)
}

/// The lines of the requests file.
fn requests(target: &Target) -> Result<Vec<String>> {
    Ok(
        target_root::read_optional(&dir(target).join(SETTINGS_REQUESTS))?
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// The running boot's id.
fn boot_id(target: &Target) -> Result<String> {
    let path = target.proc_dir.join("sys/kernel/random/boot_id");
    Ok(fs::read_to_string(&path)
        .with_context(|| format!("reading '{}'", path.display()))?
        .trim()
        .to_string())
}

/// The newest set-aside folder.
fn set_aside(target: &Target) -> Result<Option<SetAside>> {
    let dir = dir(target).join(SETTINGS_SET_ASIDE_DIR);
    let Some((name, _)) = folders(&dir)?.into_iter().max_by_key(|(_, time)| *time) else {
        return Ok(None);
    };
    let folder = dir.join(&name);
    let paths = target_root::read_optional(&folder.join(SETTINGS_MOVED_LIST))?
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    let fstab = paths
        .iter()
        .any(|p| p == "fstab")
        .then(|| folder.join("fstab").display().to_string());
    Ok(Some(SetAside {
        this_boot: name == boot_id(target)?,
        boot_id: name,
        folder: folder.display().to_string(),
        paths,
        fstab,
    }))
}

/// Everything `recab status` shows about the settings.
pub(crate) fn state(target: &Target) -> Result<State> {
    let (settings, reason) = settings_word()?;
    Ok(State {
        settings,
        reason,
        set_aside: set_aside(target)?,
        saved: saved(target)?,
        save_points: save_points(target)?,
        requests: requests(target)?,
    })
}

/// Keep the [`SET_ASIDE_KEPT`] newest set-aside folders and remove the
/// older ones (`recab started`). Returns what was removed.
pub(crate) fn prune_set_aside(target: &Target) -> Result<Vec<PathBuf>> {
    let dir = dir(target).join(SETTINGS_SET_ASIDE_DIR);
    let mut found = folders(&dir)?;
    found.sort_by_key(|a| std::cmp::Reverse(a.1));
    let mut removed = Vec::new();
    for (name, _) in found.into_iter().skip(SET_ASIDE_KEPT) {
        let path = dir.join(name);
        fs::remove_dir_all(&path).with_context(|| format!("removing '{}'", path.display()))?;
        removed.push(path);
    }
    Ok(removed)
}

// ---- settings that hide what a root ships ----

/// How a setting hides what a root ships.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HiddenKind {
    /// The upper holds the path with other content than the root ships.
    File,
    /// The upper removed a path the root ships.
    Whiteout,
    /// The upper's folder hides every file the root ships in it, also those
    /// a later release adds.
    Opaque,
}

/// One setting that hides what a root ships. The way back:
/// `recab settings reset <path>`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HiddenSetting {
    /// The path under /etc (`/etc/x`).
    pub path: String,
    pub kind: HiddenKind,
}

fn is_whiteout(meta: &fs::Metadata) -> bool {
    meta.file_type().is_char_device() && meta.rdev() == 0
}

fn is_opaque(entry: &crate::filesystem::Entry) -> Result<bool> {
    Ok(crate::filesystem::xattrs(&entry.path())?
        .iter()
        .any(|(name, value)| name == b"trusted.overlay.opaque" && value == b"y"))
}

/// The shipped node at `relative`, or `None` (also when a folder on the way
/// is a link: the overlay would show the upper's then).
fn shipped_meta(shipped: &Root, relative: &Path) -> Option<fs::Metadata> {
    shipped.metadata(relative).ok().flatten()
}

fn same_file(upper: &Root, shipped: &Root, relative: &Path) -> Result<bool> {
    let mut a = upper.entry(relative, false)?.open()?;
    let mut b = shipped.entry(relative, false)?.open()?;
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

fn hidden_in(
    upper: &Root,
    shipped: &Root,
    relative: &Path,
    found: &mut Vec<HiddenSetting>,
) -> Result<()> {
    for name in upper.names(relative)? {
        let path = relative.join(&name);
        let Some(meta) = upper.metadata(&path)? else {
            continue;
        };
        let theirs = shipped_meta(shipped, &path);
        let mut add = |kind| {
            found.push(HiddenSetting {
                path: format!("/etc/{}", path.display()),
                kind,
            })
        };
        if is_whiteout(&meta) {
            if theirs.is_some() {
                add(HiddenKind::Whiteout);
            }
            continue;
        }
        let Some(theirs) = theirs else {
            continue;
        };
        if meta.is_dir() {
            if !theirs.is_dir() {
                add(HiddenKind::File);
            } else if is_opaque(&upper.entry(&path, false)?)? {
                add(HiddenKind::Opaque);
            } else {
                hidden_in(upper, shipped, &path, found)?;
            }
            continue;
        }
        let differs = if meta.is_file() && theirs.is_file() {
            !same_file(upper, shipped, &path)?
        } else if meta.file_type().is_symlink() && theirs.file_type().is_symlink() {
            upper.entry(&path, false)?.read_link()? != shipped.entry(&path, false)?.read_link()?
        } else {
            true
        };
        if differs {
            add(HiddenKind::File);
        }
    }
    Ok(())
}

/// The settings in the stored upper of `target` that hide what the root
/// whose `/etc` is `shipped_etc` ships: upper files with other content than
/// the shipped path, whiteouts over shipped paths, opaque folders over
/// shipped folders. None when there is no stored upper.
pub(crate) fn hidden(target: &Target, shipped_etc: &Path) -> Result<Vec<HiddenSetting>> {
    let upper_dir = upper(target);
    if !target_root::exists(&upper_dir)? {
        return Ok(Vec::new());
    }
    let upper = Root::open(&upper_dir)?;
    let shipped = Root::open(shipped_etc)?;
    let mut found = Vec::new();
    hidden_in(&upper, &shipped, Path::new(""), &mut found).with_context(|| {
        format!(
            "comparing '{}' with '{}'",
            upper_dir.display(),
            shipped_etc.display()
        )
    })?;
    Ok(found)
}

// ---- the saved upper ----

fn c_path(path: &Path) -> Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

/// Owner, mode (not for links), extended attributes and times of `meta` on
/// `to`, which is not followed.
fn set_attributes(to: &Path, meta: &fs::Metadata, xattrs: &[(Vec<u8>, Vec<u8>)]) -> Result<()> {
    std::os::unix::fs::lchown(to, Some(meta.uid()), Some(meta.gid()))
        .with_context(|| format!("setting the owner of '{}'", to.display()))?;
    if !meta.file_type().is_symlink() {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(to, fs::Permissions::from_mode(meta.mode() & 0o7777))
            .with_context(|| format!("setting the mode of '{}'", to.display()))?;
    }
    crate::filesystem::set_xattrs(to, xattrs)
        .with_context(|| format!("setting the extended attributes of '{}'", to.display()))?;
    let times = [
        libc::timespec {
            tv_sec: meta.atime() as libc::time_t,
            tv_nsec: meta.atime_nsec() as _,
        },
        libc::timespec {
            tv_sec: meta.mtime() as libc::time_t,
            tv_nsec: meta.mtime_nsec() as _,
        },
    ];
    let name = c_path(to)?;
    // SAFETY: the name and the two timespecs live through the call.
    if unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            name.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("setting the times of '{}'", to.display()));
    }
    Ok(())
}

/// Copy the node `from` to `to` faithfully: folders with all they hold,
/// files, links, whiteouts and other device nodes, with owners, modes,
/// times and every extended attribute (`trusted.overlay.*` included).
/// Hard links stay hard links within the copy. At the top level of the
/// upper, the names in `skip` are left out.
fn copy_node(
    from: &Path,
    to: &Path,
    links: &mut std::collections::BTreeMap<(u64, u64), PathBuf>,
    skip: &[&str],
) -> Result<()> {
    let meta =
        fs::symlink_metadata(from).with_context(|| format!("reading '{}'", from.display()))?;
    let xattrs = crate::filesystem::xattrs(from)?;
    let kind = meta.file_type();
    if kind.is_dir() {
        // Closed until its own mode is set below, after its contents.
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
            .create(to)
            .with_context(|| format!("creating '{}'", to.display()))?;
        let mut names = fs::read_dir(from)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        names.sort();
        for name in names {
            if name.to_str().is_some_and(|n| skip.contains(&n)) {
                continue;
            }
            let (from, to) = (from.join(&name), to.join(&name));
            if let Err(err) = copy_node(&from, &to, links, &[]) {
                let gone = fs::symlink_metadata(&from)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                if !gone {
                    return Err(err);
                }
                // Another program's short-lived file: not part of the copy,
                // and neither is what was already made of it.
                let _ = fs::remove_dir_all(&to).or_else(|_| fs::remove_file(&to));
            }
        }
    } else if !kind.is_symlink()
        && meta.nlink() > 1
        && links.contains_key(&(meta.dev(), meta.ino()))
    {
        fs::hard_link(&links[&(meta.dev(), meta.ino())], to)
            .with_context(|| format!("linking '{}'", to.display()))?;
        return Ok(());
    } else if kind.is_file() {
        fs::copy(from, to).with_context(|| format!("copying '{}'", from.display()))?;
    } else if kind.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)
            .with_context(|| format!("creating '{}'", to.display()))?;
    } else {
        let name = c_path(to)?;
        // SAFETY: the name lives through the call; mode and device number
        // are the source node's (a whiteout is a character device 0:0).
        if unsafe {
            libc::mknod(
                name.as_ptr(),
                meta.mode() as libc::mode_t,
                meta.rdev() as libc::dev_t,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("creating '{}'", to.display()));
        }
    }
    if !kind.is_dir() && !kind.is_symlink() && meta.nlink() > 1 {
        links.insert((meta.dev(), meta.ino()), to.to_path_buf());
    }
    set_attributes(to, &meta, &xattrs)
}

/// The account locks, held until dropped: glibc's lock file (shadow-utils)
/// and busybox's `<file>+` names, which are removed again on drop.
struct AccountLock {
    _lock_file: fs::File,
    held: Vec<PathBuf>,
}

impl Drop for AccountLock {
    fn drop(&mut self) {
        for path in self.held.iter().rev() {
            if let Err(err) = fs::remove_file(path) {
                eprintln!(
                    "recab: warning: removing '{}' failed ({err}); remove it, or busybox's passwd and adduser cannot change the account files",
                    path.display()
                );
            }
        }
    }
}

/// The account locks; `None` when `/etc` is read-only at this boot (then no
/// program can change the account files either).
fn account_lock(target: &Target) -> Result<Option<AccountLock>> {
    let Some(lock_file) = account_lock_file(target)? else {
        return Ok(None);
    };
    let mut lock = AccountLock {
        _lock_file: lock_file,
        held: Vec::new(),
    };
    for name in ACCOUNT_EDIT_FILES {
        let path = target.root.join("etc").join(format!("{name}+"));
        let deadline = Instant::now() + ACCOUNT_EDIT_WAIT;
        loop {
            use std::os::unix::fs::OpenOptionsExt;
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(_) => {
                    lock.held.push(path);
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Instant::now() >= deadline {
                        return Err(refuse(format!(
                            "'{}' exists, so the account files cannot be locked for the copy of the settings: busybox's passwd, adduser, addgroup \
                             or deluser is changing them, or one of them stopped and left the file behind. Let it finish and run the command again; \
                             if none of them runs, remove '{}' and run the command again",
                            path.display(),
                            path.display()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(err) => {
                    return Err(
                        anyhow::Error::from(err).context(format!("creating '{}'", path.display()))
                    )
                }
            }
        }
    }
    Ok(Some(lock))
}

/// glibc's account lock file, locked; `None` when `/etc` is read-only.
fn account_lock_file(target: &Target) -> Result<Option<fs::File>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let path = target.root.join(ACCOUNT_LOCK);
    let file = match fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(file) => file,
        Err(err) if err.raw_os_error() == Some(libc::EROFS) => return Ok(None),
        Err(err) => {
            return Err(anyhow::Error::from(err).context(format!("opening '{}'", path.display())))
        }
    };
    let deadline = Instant::now() + ACCOUNT_LOCK_WAIT;
    loop {
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as _;
        lock.l_whence = libc::SEEK_SET as _;
        // SAFETY: fcntl with a flock this function owns.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &lock) } == 0 {
            return Ok(Some(file));
        }
        let err = std::io::Error::last_os_error();
        if !matches!(
            err.raw_os_error(),
            Some(libc::EAGAIN | libc::EACCES | libc::EINTR)
        ) {
            return Err(anyhow::Error::from(err).context(format!("locking '{}'", path.display())));
        }
        if Instant::now() >= deadline {
            return Err(refuse(format!(
                "another program holds the account lock '{}' for more than {} seconds (passwd, useradd or adduser); \
                 finish it and run the command again",
                path.display(),
                ACCOUNT_LOCK_WAIT.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Where [`save_upper`] saves the settings before the update to `serial`.
pub(crate) fn before_update(target: &Target, serial: u64) -> PathBuf {
    dir(target).join(format!("{SETTINGS_SAVED_PREFIX}{serial}"))
}

/// Save a faithful copy of the stored upper as `before-<serial>` (the
/// account files under the account locks) and keep the [`SAVED_KEPT`]
/// newest. Returns what to tell the person.
pub(crate) fn save_upper(target: &Target, serial: u64) -> Result<Vec<String>> {
    let dir = dir(target);
    let upper = upper(target);
    if !target_root::exists(&upper)? {
        return Ok(vec![format!(
            "There are no stored settings to save ({} does not exist).",
            upper.display()
        )]);
    }
    let name = format!("{SETTINGS_SAVED_PREFIX}{serial}");
    let done = dir.join(&name);
    // A re-run for the same release keeps the first snapshot: replacing it
    // would overwrite the good pre-update settings with the current, possibly
    // broken, ones, and delete the copy a restore comes from.
    if target_root::exists(&done)? {
        return Ok(vec![format!(
            "The settings saved as {name} from the earlier run were kept ('recab settings restore {name}' brings them back); the current settings were not saved again."
        )]);
    }
    copy_upper(target, &name)?;
    let mut notes = vec![format!(
        "Saved this computer's settings as {} ('recab settings restore {name}' brings them back).",
        done.display()
    )];
    let pending = requests(target)?;
    for old in saved(target)?.into_iter().skip(SAVED_KEPT) {
        // One that a waiting restore names is still needed.
        if pending.contains(&format!("restore {}", old.name)) {
            continue;
        }
        fs::remove_dir_all(&old.path).with_context(|| format!("removing '{}'", old.path))?;
        notes.push(format!("Removed the older saved settings {}.", old.path));
    }
    Ok(notes)
}

/// Flush the filesystem that holds `folder`, so that a power cut after the
/// rename that follows cannot leave a copy with empty files.
fn sync_filesystem(folder: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let file = fs::File::open(folder).with_context(|| format!("opening '{}'", folder.display()))?;
    // SAFETY: syncfs on a descriptor this function owns.
    if unsafe { libc::syncfs(file.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("flushing the filesystem of '{}'", folder.display()));
    }
    Ok(())
}

/// Copy the stored upper to the settings folder `name`: written as
/// `.saving-<name>` (the account files under the account locks), flushed, then
/// renamed, so a folder called `name` is always whole.
fn copy_upper(target: &Target, name: &str) -> Result<()> {
    let dir = dir(target);
    let upper = upper(target);
    let done = dir.join(name);
    let saving = dir.join(format!("{SAVING_PREFIX}{name}"));
    if target_root::exists(&saving)? {
        fs::remove_dir_all(&saving).with_context(|| format!("removing '{}'", saving.display()))?;
    }
    let mut links = std::collections::BTreeMap::new();
    copy_node(&upper, &saving, &mut links, SETTINGS_ACCOUNT_FILES)?;
    {
        let _lock = account_lock(target)?;
        for file in SETTINGS_ACCOUNT_FILES {
            let from = upper.join(file);
            if fs::symlink_metadata(&from).is_ok() {
                copy_node(&from, &saving.join(file), &mut links, &[])?;
            }
        }
        // The folder's own times, which adding the account files changed.
        let meta = fs::symlink_metadata(&upper)?;
        set_attributes(&saving, &meta, &crate::filesystem::xattrs(&upper)?)?;
    }
    sync_filesystem(&saving)?;
    fs::rename(&saving, &done)
        .with_context(|| format!("renaming '{}' to '{}'", saving.display(), done.display()))?;
    target_root::sync_dir(&dir)?;
    Ok(())
}

// ---- save points ----

/// What `recab settings save` did.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct SettingsSaved {
    pub schema_version: u32,
    /// The save point; `None` when there was nothing to save.
    pub name: Option<String>,
    pub path: Option<String>,
    /// What to tell the person.
    pub notes: Vec<String>,
}

/// Remove what a save that was stopped left (`.saving-saved-*`). Its name holds
/// the time, so no later save reuses it. Under the recab lock only.
fn remove_stopped_saves(dir: &Path) -> Result<()> {
    let prefix = format!("{SAVING_PREFIX}{SETTINGS_SAVE_POINT_PREFIX}");
    for (name, _) in folders(dir)? {
        if name.starts_with(&prefix) {
            let path = dir.join(name);
            fs::remove_dir_all(&path).with_context(|| format!("removing '{}'", path.display()))?;
        }
    }
    Ok(())
}

/// Keep the [`SAVE_POINTS_KEPT`] newest save points and remove the older ones,
/// but never `made` (the clock may have gone back) and never one a pending
/// `restore` request names.
fn prune_save_points(target: &Target, made: &str, notes: &mut Vec<String>) -> Result<()> {
    let pending = requests(target)?;
    for old in save_points(target)?.into_iter().skip(SAVE_POINTS_KEPT) {
        if old.name == made || pending.contains(&format!("restore {}", old.name)) {
            continue;
        }
        fs::remove_dir_all(&old.path).with_context(|| format!("removing '{}'", old.path))?;
        notes.push(format!("Removed the older save point {}.", old.path));
    }
    Ok(())
}

/// `recab settings save`: a copy of the stored settings as they are now,
/// `saved-<UTC time>`, which `recab settings restore` brings back.
pub fn save() -> Result<SettingsSaved> {
    require_root("settings save")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let target = &running.target;
    let nothing = |why: String| SettingsSaved {
        schema_version: 1,
        name: None,
        path: None,
        notes: vec![why],
    };
    match settings_word()?.0.as_deref() {
        Some(SETTINGS_TEMPORARY) => {
            return Ok(nothing(
                "Nothing was saved: this boot started with the settings the root ships, and changes made now are lost at restart, so there is nothing to protect. The save points stay as they are."
                    .into(),
            ))
        }
        Some(SETTINGS_LOCKED) => {
            return Ok(nothing(
                "Nothing was saved: the settings are locked at this boot and /etc is read-only ('recab status' says why). The save points stay as they are."
                    .into(),
            ))
        }
        _ => {}
    }
    let upper = upper(target);
    if !target_root::exists(&upper)? {
        return Ok(nothing(format!(
            "There are no stored settings to save ({} does not exist).",
            upper.display()
        )));
    }
    let dir = dir(target);
    let name = format!(
        "{SETTINGS_SAVE_POINT_PREFIX}{}",
        crate::time::digits(std::time::SystemTime::now())
    );
    let done = dir.join(&name);
    let mut saved = SettingsSaved {
        schema_version: 1,
        name: Some(name.clone()),
        path: Some(done.display().to_string()),
        notes: Vec::new(),
    };
    // One of this name was saved in this same second.
    if target_root::exists(&done)? {
        saved.notes.push(format!(
            "The settings were saved as {name} a moment ago ('recab settings restore {name}' brings them back)."
        ));
        return Ok(saved);
    }
    remove_stopped_saves(&dir)?;
    copy_upper(target, &name)?;
    saved.notes.push(format!(
        "Saved this computer's settings as {} ('recab settings restore {name}' brings them back).",
        done.display()
    ));
    // The save is made; an old one that stays is no reason to call it failed.
    if let Err(err) = prune_save_points(target, &name, &mut saved.notes) {
        saved
            .notes
            .push(format!("Removing older save points failed: {err:#}"));
    }
    Ok(saved)
}

// ---- requests for the next boot ----

/// `recab settings reset` and `recab settings restore`: the requests for
/// the next boot.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct SettingsRequests {
    pub schema_version: u32,
    /// The file the next boot reads.
    pub file: String,
    /// Its lines after this command.
    pub requests: Vec<String>,
    /// What to tell the person.
    pub notes: Vec<String>,
}

fn write_requests(
    target: &Target,
    lines: &[String],
    notes: Vec<String>,
) -> Result<SettingsRequests> {
    let file = dir(target).join(SETTINGS_REQUESTS);
    let mut text = lines.join("\n");
    text.push('\n');
    target_root::write_durable(&file, text.as_bytes(), Some(0o644))
        .with_context(|| format!("writing '{}'", file.display()))?;
    Ok(SettingsRequests {
        schema_version: 1,
        file: file.display().to_string(),
        requests: lines.to_vec(),
        notes,
    })
}

/// `path` as a request names it: relative to /etc, with no leading `/`, no
/// `.`, `..` or empty component. Accepts a path relative to /etc or an
/// absolute path below /etc.
fn normalized(path: &str) -> Result<String> {
    if path.chars().any(char::is_control) {
        return Err(refuse(format!(
            "'{}' holds a control character; name the setting by its plain path below /etc",
            path.escape_debug()
        )));
    }
    let relative = if let Some(rest) = path.strip_prefix('/') {
        let rest = rest.trim_start_matches('/');
        match rest.strip_prefix("etc") {
            Some(below) if below.is_empty() || below.starts_with('/') => below.to_string(),
            _ => {
                return Err(refuse(format!(
                    "'{path}' is not below /etc; settings are the files below /etc. Name it as /etc/<path> or relative to /etc"
                )))
            }
        }
    } else {
        path.to_string()
    };
    let mut parts = Vec::new();
    for part in relative.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(refuse(format!(
                    "'{path}' contains '..'; name the setting by its path below /etc without it"
                )))
            }
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        return Err(refuse(format!(
            "'{path}' names /etc itself; 'recab settings reset' takes the files below it. To start with \
             all the settings the root ships, pick the root's 'shipped settings' entry in the boot menu"
        )));
    }
    Ok(parts.join("/"))
}

/// The outermost requested path in `all` that `path` lies below, if any.
fn covering<'a>(path: &str, all: &'a [String]) -> Option<&'a str> {
    all.iter()
        .map(String::as_str)
        .filter(|outer| {
            path.strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .min_by_key(|outer| outer.len())
}

/// `recab settings reset PATH...`: at the next boot each path is set aside
/// from the upper, so the root's own version shows again.
pub fn reset(paths: &[String]) -> Result<SettingsRequests> {
    require_root("settings reset")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let target = &running.target;
    let wanted = paths
        .iter()
        .map(|p| normalized(p))
        .collect::<Result<Vec<_>>>()?;
    let before = requests(target)?;
    let pending = before
        .iter()
        .filter_map(|l| l.strip_prefix("reset "))
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut all = Vec::<String>::new();
    for path in pending.iter().chain(&wanted) {
        if !all.contains(path) {
            all.push(path.clone());
        }
    }
    // A path below another requested one goes with that one: a second move
    // would find its place in the set-aside folder taken. The ancestors go
    // first in the file.
    let mut kept = all
        .iter()
        .filter(|p| covering(p, &all).is_none())
        .cloned()
        .collect::<Vec<_>>();
    kept.sort_by_key(|p| p.matches('/').count());
    let mut lines = before
        .iter()
        .filter(|l| !l.starts_with("reset "))
        .cloned()
        .collect::<Vec<_>>();
    lines.extend(kept.iter().map(|p| format!("reset {p}")));
    let upper_dir = upper(target);
    let mut notes = Vec::new();
    for path in pending.iter().filter(|p| !wanted.contains(p)) {
        if let Some(outer) = covering(path, &all) {
            notes.push(format!(
                "The pending request for /etc/{path} is dropped: /etc/{outer} is reset too, and that request covers it."
            ));
        }
    }
    for path in wanted {
        if let Some(outer) = covering(&path, &all) {
            notes.push(format!(
                "/etc/{path} is inside /etc/{outer}, which is reset too; that request covers it."
            ));
            continue;
        }
        let held = fs::symlink_metadata(upper_dir.join(&path)).is_ok();
        notes.push(if held {
            format!(
                "At the next boot /etc/{path} goes back to what the root ships; your version is moved to {}/<boot id>/{path}.",
                dir(target).join(SETTINGS_SET_ASIDE_DIR).display()
            )
        } else {
            format!(
                "The stored settings hold nothing at /etc/{path} now, so /etc/{path} is already the root's; the request does nothing unless you change it before the next boot."
            )
        });
    }
    notes.push("Restart when ready.".into());
    write_requests(target, &lines, notes)
}

/// What `recab settings hidden` returns (`--json`).
pub const SETTINGS_HIDDEN_SCHEMA_VERSION: u32 = 1;

/// Which root's shipped `/etc` to compare the stored upper against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum HiddenRoot {
    Booted,
    Other,
}

/// The settings in `/var/lib/recab/etc/upper` that hide what a root ships.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct SettingsHidden {
    pub schema_version: u32,
    pub root: crate::Slot,
    pub entries: Vec<HiddenSetting>,
}

/// `recab settings hidden [--root booted|other]`: compare only the stored
/// overlay upper against one root's shipped `/etc` (no full two-root scan).
pub fn settings_hidden(which: HiddenRoot) -> Result<SettingsHidden> {
    require_root("settings hidden")?;
    let running = Running::read()?;
    match which {
        HiddenRoot::Booted => {
            let bare = running.bare_root()?;
            let entries = hidden(&running.target, &bare.join("etc"))?;
            Ok(SettingsHidden {
                schema_version: SETTINGS_HIDDEN_SCHEMA_VERSION,
                root: running.booted,
                entries,
            })
        }
        HiddenRoot::Other => {
            let other = running.other();
            let (point, _mounted) = match running.other_mount()? {
                Some(point) => (point, None),
                None => {
                    let device = crate::other::device(running.record.uuid(other))?;
                    let fsdev = crate::luks::open_other(&device, &format!("root {other}"))?;
                    let at = Path::new(crate::other::OTHER_MOUNT).with_file_name("settings-hidden");
                    let mounted =
                        crate::other::Mounted::new(&fsdev, &at, "ro,noload,nosuid,nodev,noexec")?;
                    (mounted.point.clone(), Some(mounted))
                }
            };
            let entries = hidden(&running.target, &point.join("etc"))?;
            Ok(SettingsHidden {
                schema_version: SETTINGS_HIDDEN_SCHEMA_VERSION,
                root: other,
                entries,
            })
        }
    }
}

/// `recab settings restore NAME` (`before-<serial>` or `saved-<UTC time>`): at
/// the next boot the saved upper is copied over the current one, which is moved to the set-aside
/// folder; the saved copy stays, so it can be restored again. Asks first;
/// without a terminal it needs `yes`.
pub fn restore(name: &str, yes: bool) -> Result<SettingsRequests> {
    require_root("settings restore")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let target = &running.target;
    let updates = saved(target)?;
    let points = save_points(target)?;
    let aside = dir(target).join(SETTINGS_SET_ASIDE_DIR);
    // What is brought back, as the question says it.
    let brought = if let Some(chosen) = updates.iter().find(|s| s.name == name) {
        let saved_at = fs::metadata(&chosen.path)
            .and_then(|m| m.modified())
            .map(crate::time::rfc3339)
            .unwrap_or_else(|_| "an unknown time".into());
        format!(
            "as they were before the update to release serial {} (saved {saved_at})",
            chosen.serial
        )
    } else if let Some(chosen) = points.iter().find(|s| s.name == name) {
        format!("as they were when they were saved, at {}", chosen.saved_at)
    } else {
        let names = updates
            .iter()
            .map(|s| s.name.as_str())
            .chain(points.iter().map(|s| s.name.as_str()))
            .collect::<Vec<_>>();
        return Err(refuse(format!(
            "there are no saved settings called '{name}' in {}; saved: {}",
            dir(target).display(),
            if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            }
        )));
    };
    let question = format!(
        "Restoring {name} brings back the settings in /etc {brought}. \
At the next boot every change to /etc made since then is given up: a password changed since is the old one again, and \
networks, users and other settings added since are gone. The saved settings stay in place, so they can be restored again; the current settings are moved to {}/<boot id>/{SETTINGS_UPPER} (set-aside keeps the 5 newest folders).",
        aside.display()
    );
    if !yes {
        // SAFETY: isatty only reads the descriptor's state.
        if unsafe { libc::isatty(0) } != 1 {
            return Err(refuse(format!(
                "{question} recab asks before it writes this request, and there is no terminal to ask on; '--yes' writes it without asking"
            )));
        }
        eprint!("{question}\nWrite the request? [y/N] ");
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Err(refuse(
                "nothing was written; the settings stay as they are ('--yes' writes the request without asking)",
            ));
        }
    }
    let mut lines = requests(target)?
        .into_iter()
        .filter(|l| !l.starts_with("restore "))
        .collect::<Vec<_>>();
    lines.push(format!("restore {name}"));
    let notes = vec![
        format!("At the next boot the settings saved as {name} are copied over the current ones and stay saved for another restore; the current ones are moved to {}/<boot id>/{SETTINGS_UPPER} (set-aside keeps the 5 newest folders).", aside.display()),
        "Restart when ready.".into(),
    ];
    write_requests(target, &lines, notes)
}
