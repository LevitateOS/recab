//! What a read-only root needs to run: links and drop-ins that keep
//! services from writing to it. Written by `install-unit` and `init`, and
//! applied to the other root as the last write of every `copy` and `update`.
//! `/etc` is the computer's settings (REQ-8) and writable, so what services
//! write there (system accounts, host keys, the clock's drift file) is no
//! longer kept away from it; the files recab wrote for that earlier are on
//! the retired list and removed when their text is recab's.
//! The NetworkManager part (resolv.conf, the conf.d drop-in) applies only to a
//! root that has NetworkManager, which the `network` group installs; the boot
//! step runs after the software step, so a desktop install has it by then.
use crate::error::refuse;
use crate::filesystem::Root;
use anyhow::{Context, Result};
use distro_profile::InitSystem;
use std::path::Path;

/// The name of every drop-in recab writes.
pub(crate) const POLICY_FILE: &str = "90-recab-immutable.conf";
/// Where NetworkManager keeps the running system's resolv.conf.
pub(crate) const NM_RESOLV: &str = "/run/NetworkManager/resolv.conf";
const DROPIN: &str = "[Unit]\nConditionKernelCommandLine=!recab.immutable\n";
const NM_DYNAMIC: &str = "[main]\nrc-manager=symlink\n";
const NM_STATIC: &str = "[main]\nrc-manager=unmanaged\n";
/// The `network` group's NetworkManager program, on all three OSes (Fedora,
/// Rocky and Alpine ship it in usr/sbin; a merged-/usr root may list it in usr/bin).
const NM_PROGRAMS: &[&str] = &["usr/sbin/NetworkManager", "usr/bin/NetworkManager"];
const SKIP_UNITS: &[&str] = &[
    "systemd-remount-fs.service",
    "systemd-update-done.service",
    "systemd-firstboot.service",
    "ldconfig.service",
    "systemd-hwdb-update.service",
];
/// Drop-ins recab wrote earlier, removed when their text is [`DROPIN`]:
/// these units write machine state, which `/etc` now holds.
const RETIRED_DROPINS: &[&str] = &["systemd-sysusers.service", "sshd-keygen@.service"];
/// The block recab appended to OpenRC's `conf.d/hwclock` earlier, cut out
/// again; the clock's drift file is a setting now.
const RETIRED_CLOCK: &str = "# recab immutable clock\nclock_adjfile=\"NO\"\n";
const RETIRED_CLOCK_MARK: &str = "# recab immutable clock";
pub(crate) const HWCLOCK: &str = "etc/conf.d/hwclock";

fn dropin(unit: &str) -> String {
    format!("etc/systemd/system/{unit}.d/90-recab-immutable.conf")
}

enum Action {
    /// Write this text.
    Write(String),
    /// Make a link to this target.
    Link(&'static str),
    /// Remove a retired file, and its folder when that is empty then.
    Remove,
}
struct Change {
    path: String,
    action: Action,
}
pub(crate) struct Policy {
    changes: Vec<Change>,
    /// Retired files left because their text is not recab's, one line each.
    pub notes: Vec<String>,
}
impl Policy {
    pub fn check(root: &Path, init: InitSystem) -> Result<Self> {
        let opened = Root::open(root)?;
        let mut changes = Vec::new();
        // NetworkManager is the `network` group's, not the base's: a root
        // without it keeps its resolv.conf as it is, and gets no drop-in.
        let mut has_nm = false;
        for program in NM_PROGRAMS {
            // A merged-/usr root links usr/sbin to bin, so that spelling is not a directory there; usr/bin finds it.
            has_nm |= match opened.file_type(Path::new(program)) {
                Ok(kind) => kind.is_some(),
                Err(err) => match err
                    .chain()
                    .find_map(|e| e.downcast_ref::<std::io::Error>())
                    .and_then(|io| io.raw_os_error())
                {
                    Some(libc::ENOTDIR | libc::ELOOP) => false,
                    _ => return Err(err),
                },
            };
        }
        for p in ["etc/mtab", "etc/resolv.conf"] {
            if p == "etc/resolv.conf" && !has_nm {
                continue;
            }
            let meta = opened
                .file_type(Path::new(p))
                .with_context(|| format!("checking runtime policy {p}"))?;
            let target = if p == "etc/mtab" {
                "/proc/self/mounts"
            } else {
                NM_RESOLV
            };
            match meta {
                Some(libc::S_IFLNK) => {
                    let link = opened.entry(Path::new(p), false)?.read_link()?;
                    if !names_target(&link, "/etc", target)
                        && !(p == "etc/mtab" && names_target(&link, "/etc", "/proc/mounts"))
                    {
                        return Err(refuse(format!(
                            "{p} does not use the supported runtime target"
                        )));
                    }
                }
                Some(libc::S_IFREG) if p == "etc/resolv.conf" => {} // Explicit static DNS remains immutable.
                Some(m) if m != libc::S_IFREG => {
                    return Err(refuse("runtime path has an unsupported type"));
                }
                _ => changes.push(Change {
                    path: p.into(),
                    action: Action::Link(target),
                }),
            }
        }
        if has_nm {
            let static_dns = opened
                .file_type(Path::new("etc/resolv.conf"))?
                .is_some_and(|m| m == libc::S_IFREG);
            add(
                &opened,
                &mut changes,
                "etc/NetworkManager/conf.d/90-recab-immutable.conf",
                if static_dns { NM_STATIC } else { NM_DYNAMIC },
                &[NM_STATIC, NM_DYNAMIC],
            )?;
        }
        if init == InitSystem::Systemd {
            for unit in SKIP_UNITS {
                add(
                    &opened,
                    &mut changes,
                    &format!("etc/systemd/system/{unit}.d/90-recab-immutable.conf"),
                    DROPIN,
                    &[DROPIN],
                )?;
            }
        }
        let mut notes = Vec::new();
        for unit in RETIRED_DROPINS {
            let p = dropin(unit);
            match opened.file_type(Path::new(&p)) {
                Ok(Some(libc::S_IFREG)) => {
                    if opened.optional_text(Path::new(&p))?.as_deref() == Some(DROPIN) {
                        changes.push(Change {
                            path: p,
                            action: Action::Remove,
                        });
                    } else {
                        notes.push(format!(
                            "/{p} is not the text recab wrote, so it was left as it is; recab no longer skips {unit} on a locked root. Remove the file if you did not make it."
                        ));
                    }
                }
                Ok(Some(_)) => notes.push(format!(
                    "/{p} is not a regular file, so it was left as it is; recab no longer skips {unit} on a locked root."
                )),
                Ok(None) => {}
                // A folder on the way is not a folder: nothing recab wrote.
                Err(_) => {}
            }
        }
        if let Some(text) = opened.optional_text(Path::new(HWCLOCK))? {
            if text.contains(RETIRED_CLOCK_MARK) {
                if text.contains(RETIRED_CLOCK) {
                    changes.push(Change {
                        path: HWCLOCK.into(),
                        action: Action::Write(text.replacen(RETIRED_CLOCK, "", 1)),
                    });
                } else {
                    notes.push(format!(
                        "/{HWCLOCK} holds a changed '{RETIRED_CLOCK_MARK}' block, so it was left as it is; recab no longer turns the clock's drift file off. Remove the block if you did not make it."
                    ));
                }
            }
        }
        Ok(Self { changes, notes })
    }
    pub fn apply(self, root: &Path) -> Result<()> {
        let opened = Root::open(root)?;
        for change in self.changes {
            let entry = opened
                .entry(Path::new(&change.path), true)
                .with_context(|| format!("opening runtime policy {}", change.path))?;
            if let Some(m) = entry.file_type()? {
                if m != libc::S_IFREG {
                    return Err(refuse("runtime policy target changed type"));
                }
                // Detach before changing configuration: no writes through aliases.
                entry.remove_file()?;
            }
            match change.action {
                Action::Write(text) => entry.write(text.as_bytes(), 0o644)?,
                Action::Link(target) => entry.symlink(Path::new(target))?,
                Action::Remove => {
                    if let Some(folder) = Path::new(&change.path).parent() {
                        if opened.names(folder)?.is_empty() {
                            let parent = opened.entry(folder, false)?;
                            std::fs::remove_dir(parent.path()).with_context(|| {
                                format!("removing the empty folder /{}", folder.display())
                            })?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
/// Whether the symlink target `link`, resolved lexically from the directory
/// `dir` (never followed on the host: the root may be mounted elsewhere),
/// names `wanted`. Absolute and relative spellings (`/proc/self/mounts`,
/// `../proc/self/mounts`) are both the distributions' own.
fn names_target(link: &Path, dir: &str, wanted: &str) -> bool {
    use std::path::Component;
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    let start = if link.is_absolute() { "" } else { dir };
    for c in Path::new(start).components().chain(link.components()) {
        match c {
            Component::Normal(n) => parts.push(n),
            Component::ParentDir => {
                parts.pop();
            }
            _ => {}
        }
    }
    parts
        .iter()
        .copied()
        .eq(Path::new(wanted).components().filter_map(|c| match c {
            Component::Normal(n) => Some(n),
            _ => None,
        }))
}
fn add(
    root: &Root,
    changes: &mut Vec<Change>,
    p: &str,
    wanted: &str,
    known: &[&str],
) -> Result<()> {
    if root
        .file_type(Path::new(p))?
        .is_some_and(|m| m != libc::S_IFREG)
    {
        return Err(refuse("runtime policy must be a regular file"));
    }
    let current = root.optional_text(Path::new(p))?;
    if current.as_deref() == Some(wanted) {
        return Ok(());
    }
    if current
        .as_deref()
        .is_some_and(|text| !known.contains(&text))
    {
        return Err(refuse(format!(
            "runtime policy '{p}' conflicts with the root's configuration"
        )));
    }
    changes.push(Change {
        path: p.into(),
        action: Action::Write(wanted.into()),
    });
    Ok(())
}

/// The init system of the root at `root`, from its os-release.
fn init_of(root: &Path) -> Result<InitSystem> {
    let opened = Root::open(root)?;
    for file in ["etc/os-release", "usr/lib/os-release"] {
        if let Some(text) = opened.optional_text(Path::new(file))? {
            return Ok(distro_profile::os_release_fact(&text, "REC_INIT")?);
        }
    }
    Err(refuse(format!("'{}' has no os-release", root.display())))
}

/// The content hash [`HWCLOCK`] has in a copy of the root at `root` when the
/// policy cut recab's old block out of it; `None` when there is none.
pub(crate) fn clock_without_block(root: &Path) -> Result<Option<String>> {
    let text = Root::open(root)?.optional_text(Path::new(HWCLOCK))?;
    Ok(text.filter(|text| text.contains(RETIRED_CLOCK)).map(|text| {
        crate::inventory::digest(text.replacen(RETIRED_CLOCK, "", 1).as_bytes())
    }))
}

/// Apply the policy, retired list included, to the other root at `root` and
/// write recab's own services there (`copy` and `update`). Never fails the
/// run: what could not be done, and retired files left because their text is
/// not recab's, come back as one line each.
pub(crate) fn apply_to_other(root: &Path) -> Vec<String> {
    let policy = (|| -> Result<Vec<String>> {
        let policy = Policy::check(root, init_of(root)?)?;
        let notes = policy.notes.clone();
        policy.apply(root)?;
        Ok(notes)
    })();
    let mut notes = policy.unwrap_or_else(|err| {
        vec![format!(
            "warning: the locked root's runtime policy could not be applied to {}: {err:#}. That root keeps the policy files it has; fix the file named and run 'recab copy' again.",
            root.display()
        )]
    });
    let services = init_of(root).and_then(|init| crate::package::place(root, init, crate::RECAB_BIN));
    if let Err(err) = services {
        notes.push(format!(
            "warning: recab's services could not be written to {}: {err:#}. Fix the file named and run 'recab copy' again.",
            root.display()
        ));
    }
    notes
}

/// The same for the other root at `root` after an update: the recab the release
/// brought writes its own files, which may be others than this one's. When it
/// cannot, this one does.
pub(crate) fn apply_by_its_own(root: &Path) -> Vec<String> {
    let done = (|| -> Result<Vec<String>> {
        let program = root.join(crate::RECAB_BIN.trim_start_matches('/'));
        let output = std::process::Command::new(&program)
            .args(["install-unit", "--init", init_of(root)?.as_str(), "--root"])
            .arg(root)
            .output()
            .with_context(|| format!("running '{}'", program.display()))?;
        let said = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            return Err(refuse(format!(
                "'{} install-unit' failed ({}): {}",
                program.display(),
                target_root::status_text(output.status),
                said.trim()
            )));
        }
        let lines = said.lines().map(|line| line.trim_start_matches("recab: "));
        Ok(lines.map(str::to_string).collect())
    })();
    done.unwrap_or_else(|err| {
        let mut notes = vec![format!(
            "warning: the new release's recab could not write its services into the other root, so this one wrote its own: {err:#}"
        )];
        notes.extend(apply_to_other(root));
        notes
    })
}
