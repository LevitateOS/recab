//! `recab update`: install a release into the other root and start it at the
//! next boot, once (docs/release-engineering.md §6a and §10).
//!
//! Before step 1, `recupdate check --json` names the release to install: a
//! newer one, or the booted root's own while that is only partly installed
//! there (the update that brought it left packages of the release before). With
//! neither, nothing is touched (`--reinstall` goes on). When the other root already holds it, unchanged since recab
//! wrote it, with both entries, only step 5 runs. Otherwise both roots are
//! compared, and a clash without an answer ends the run ([`crate::copy`]), and
//! this computer's settings are saved as `before-<serial>` before step 2.
//!
//! 1. `recupdate fetch --json` downloads and verifies the release into
//!    `/var/cache/recupdate/<serial>/`; it must be the serial `check` named.
//!    recab checks `boot.tar.zst` against
//!    its `release.json` and unpacks the kernel and initramfs.
//! 2. The copy of `recab merge`: the other root becomes a copy of the booted
//!    root and gets the programs it had of its own back. It has no boot entry
//!    until step 4.
//! 3. `recipe --system apply-release <folder>` writes the release into the
//!    other root (Recipe finds it through `recab status --json`; it gets the
//!    recab lock as descriptor 9). The files changed by hand in the other root
//!    are put back after it: it refuses to replace such a file. Then recab lists the settings that hide
//!    what the release ships and applies the runtime policy to that root.
//! 4. The other root's kernel, initramfs and entry are written; the booted
//!    root's entry and files are not touched.
//! 5. The other root's checks (filesystem, slot marker, init, no unfinished
//!    write; a problem ends the update as a partial update), then
//!    `boot-other`: the next start uses the other root once. When the
//!    firmware variables cannot be changed here, the `done` line says how to
//!    pick it in the boot menu instead (`next_boot: choose-in-menu`). Then
//!    REQ-6 decides: if it does not finish starting, the previous root starts
//!    again; if it finishes with a service failing that worked on the
//!    previous root, it is held back; otherwise it becomes the default.
//!
//! Nothing before step 5 touches the booted root, its entry or the boot
//! default. A failure leaves the other root without a boot entry; the next
//! `recab update` or `recab merge` begins again with the copy, and what the
//! other root had of its own stays saved until then.
//!
//! `recupdate` and `recipe` are found on `PATH` before any program starts,
//! run by the paths found, and get recab's environment unchanged. No variable
//! names a program for recab. `RECUPDATE_CACHE_DIR` names data, not a
//! program: recupdate reads it too, so both look in the same release folder.

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::ab::{pick_other, CopyRun, Picked, Running};
use crate::copy::CopyOptions;
use crate::entry::{INITRD_FILE, KERNEL_FILE};
use crate::error::{classified, error_class, or_class, refuse, ErrorClass};
use crate::other::OTHER_MOUNT;
use crate::other_record::{Holds, NewRelease};
use crate::settings::HiddenSetting;
use crate::target::{require_root, LOCK_FD_ENV};
use crate::Slot;

/// The number of steps `update` reports.
const STEPS: u32 = 5;
/// Where recupdate puts a fetched release, one folder per serial.
const RECUPDATE_CACHE: &str = "/var/cache/recupdate";
/// Where the kernel and initramfs of `boot.tar.zst` are unpacked.
const BOOT_FILES_DIR: &str = "/run/recab/boot-files";

/// The flags of `recab update`.
#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    /// Apply the newest release also when the booted root has it already.
    pub reinstall: bool,
    /// The copy it begins with.
    pub copy: CopyOptions,
    /// Accept a release initramfs without the unlock step on an encrypted
    /// install (a person who will replace the initramfs before the first
    /// boot of the other root).
    pub allow_initramfs_without_unlock: bool,
}

/// What `recab update` installed, or that there was nothing newer.
#[derive(Debug, Clone, Serialize)]
pub struct Updated {
    /// Nothing newer: nothing was touched; `version` and `serial` are the
    /// booted root's.
    pub up_to_date: bool,
    /// The OS's name, for the text.
    pub os_name: String,
    /// The other root held the previous system (an up-to-date run left it).
    pub other_is_previous: bool,
    pub version: String,
    pub serial: u64,
    /// The root that holds the release and starts at the next boot, once.
    pub root: Slot,
    /// The root that keeps running until the reboot (and starts again if
    /// the updated one does not finish starting).
    pub previous: Slot,
    /// How the updated root starts: `picked` (for the next boot, once) or
    /// `choose-in-menu` (the firmware variables cannot be changed here; the
    /// person picks it, as `menu` says). `None` when up to date.
    pub next_boot: Option<String>,
    /// The boot-menu way, with `choose-in-menu`.
    pub menu: Option<String>,
    /// `previous` is the boot default, so the computer goes back to it on its
    /// own.
    #[serde(skip)]
    pub previous_is_default: bool,
}

/// One line of `recab update --json` on stdout.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum UpdateLine {
    /// recab's step `n` of `of` begins.
    Step { n: u32, of: u32, text: String },
    /// A fact about the run.
    Note { text: String },
    /// The settings that hide what release `version` ships.
    HiddenSettings {
        version: String,
        entries: Vec<HiddenSetting>,
    },
    /// A progress line of recupdate or Recipe, passed through as it came,
    /// with `source` (the program's file name) added.
    Progress {
        source: String,
        #[serde(flatten)]
        #[cfg_attr(feature = "contracts", schemars(with = "serde_json::Map<String, serde_json::Value>"))]
        rest: serde_json::Map<String, serde_json::Value>,
    },
    /// The update finished.
    Done {
        restart_needed: bool,
        up_to_date: bool,
        version: String,
        serial: u64,
        /// The root that holds the release.
        root: Slot,
        /// The root that keeps running until the restart.
        previous: Slot,
        /// `picked`, `choose-in-menu`, or `None` when up to date.
        next_boot: Option<String>,
        /// The boot-menu way, with `choose-in-menu`.
        menu: Option<String>,
    },
    /// The update failed; the error's class and exit status.
    Failed {
        error: String,
        class: Option<ErrorClass>,
        code: u8,
    },
}

/// How `update` reports: human lines, or [`UpdateLine`]s on stdout.
#[derive(Clone, Copy)]
pub struct Reporter {
    pub json: bool,
}

impl Reporter {
    fn line(self, line: &UpdateLine) {
        // Never panics: a failed write means the front end is gone, which is
        // itself a stop.
        crate::stop::output(&serde_json::to_string(line).expect("plain data"));
    }

    fn step(self, n: u32, text: &str) {
        if self.json {
            self.line(&UpdateLine::Step {
                n,
                of: STEPS,
                text: text.to_string(),
            });
        } else {
            crate::stop::output(&format!("Step {n} of {STEPS}: {text}"));
        }
    }

    /// A fact about the run.
    fn note(self, text: &str) {
        if self.json {
            self.line(&UpdateLine::Note {
                text: text.to_string(),
            });
        } else {
            crate::stop::output(text);
        }
    }

    /// The settings that hide what release `version` ships.
    fn hidden_settings(self, version: &str, entries: &[HiddenSetting]) {
        if self.json {
            self.line(&UpdateLine::HiddenSettings {
                version: version.to_string(),
                entries: entries.to_vec(),
            });
        } else if !entries.is_empty() {
            let paths = entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>();
            crate::stop::output(&format!(
                "{} of your settings hide files release {version} ships: {}. Your versions stay in use; 'recab settings reset <path>' brings back the shipped file at the next boot.",
                entries.len(),
                paths.join(", ")
            ));
        }
    }

    /// The last line of a finished update.
    pub fn done(self, updated: &Updated) {
        if self.json {
            self.line(&UpdateLine::Done {
                restart_needed: !updated.up_to_date,
                up_to_date: updated.up_to_date,
                version: updated.version.clone(),
                serial: updated.serial,
                root: updated.root,
                previous: updated.previous,
                next_boot: updated.next_boot.clone(),
                menu: updated.menu.clone(),
            });
        } else if updated.up_to_date {
            crate::stop::output(&format!(
                "{} {} is up to date. Root {}{} was not touched. 'recab update --reinstall' applies the release again.",
                updated.os_name,
                updated.version,
                updated.root,
                if updated.other_is_previous { " (the previous system)" } else { "" }
            ));
        } else {
            // Not from a root that is not the default, a held-back one.
            let promise = if updated.previous_is_default {
                format!(
                    "If it does not finish starting, the computer starts root {prev} again on its own. \
If it finishes starting with a service failing that worked on root {prev}, it stays running but is not kept: \
the next start goes back to root {prev}, unless you choose to keep it ('recab keep').",
                    prev = updated.previous
                )
            } else {
                String::new()
            };
            match &updated.menu {
                Some(menu) => crate::stop::output(&format!(
                    "Root {} holds release {} (serial {}). It was not picked for the next boot: {menu} {promise}",
                    updated.root, updated.version, updated.serial
                )),
                None => crate::stop::output(&format!(
                    "Root {} holds release {} (serial {}) and starts at the next boot, once. Reboot when ready. {promise}",
                    updated.root, updated.version, updated.serial
                )),
            }
        }
    }

    /// The last line of a failed update (JSON only; the text error is
    /// printed on stderr as for every command).
    pub fn failed(self, err: &anyhow::Error) {
        if self.json {
            self.line(&UpdateLine::Failed {
                error: format!("{err:#}").replace('\n', " "),
                class: crate::error::error_class(err),
                code: crate::error::stable_exit_code(err),
            });
        }
    }
}

/// The first regular file with an execute bit called `name` on `PATH`, the
/// same lookup as recupdate's `util::which`, over the absolute entries only;
/// on a miss, the `PATH` read.
/// The one place recab reads `PATH`.
fn find_on_path(name: &str) -> std::result::Result<PathBuf, String> {
    let searched = std::env::var_os("PATH")
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    searched
        .split(':')
        .filter(|dir| dir.starts_with('/'))
        .map(|dir| Path::new(dir).join(name))
        .find(|path| {
            fs::metadata(path)
                .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        })
        .ok_or(searched)
}

/// `name` on `PATH` for `command`, or a refusal before anything was started or written.
pub(crate) fn resolve(name: &str, command: &str) -> Result<PathBuf> {
    find_on_path(name).map_err(|searched| {
        let searched = if searched.split(':').any(|dir| dir.starts_with('/')) {
            format!("searched: {searched}")
        } else {
            "PATH is empty".to_string()
        };
        refuse(format!(
            "{command} needs '{name}' on PATH ({searched}). It is part of the base system; \
nothing was changed. Run it from a root shell whose PATH includes /usr/bin."
        ))
    })
}

/// The programs `update` runs, found before any of them starts.
struct Programs {
    recupdate: PathBuf,
    recipe: PathBuf,
}

/// Run `command` with its stdout read line by line, and with null standard
/// input: with `--stop-on-stdin-close` the command's own standard input is
/// the stop pipe, and a child that inherited it would wait on it forever.
/// A JSON `progress` line is passed through (JSON) or dropped (text); a JSON
/// `step` line is shown indented (text) or dropped (JSON, where recab's own
/// steps count); every other JSON object goes to `event`; any other line
/// goes to stdout (text) or stderr (JSON). Stderr is recab's. Fails when the
/// program does: with its `failed` line's error when it printed one. A stop
/// asked while the child is silent signals it at once, so the check after
/// its last line takes effect.
fn run(
    report: Reporter,
    mut command: Command,
    mut event: impl FnMut(&serde_json::Value),
) -> Result<()> {
    let shown = format!("{command:?}");
    let source = Path::new(command.get_program())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {shown}"))?;
    crate::stop::set_child(Some(child.id()));
    let stdout = child.stdout.take().expect("stdout is piped");
    // The child's `failed` line, when it printed one. Read in a closure so
    // the pid slot below is cleared whatever the read says: a later stop
    // must never signal a reused pid.
    let read: Result<Option<String>> = (|| {
        let mut failure = None;
        for line in BufReader::new(stdout).lines() {
            let line = line.with_context(|| format!("reading the output of {shown}"))?;
            let parsed = serde_json::from_str::<serde_json::Value>(&line)
                .ok()
                .filter(serde_json::Value::is_object);
            match parsed {
                Some(value) => match value["event"].as_str() {
                    Some("progress") => {
                        if report.json {
                            let mut rest = value.as_object().cloned().unwrap_or_default();
                            rest.remove("event");
                            rest.remove("source");
                            report.line(&UpdateLine::Progress {
                                source: source.clone(),
                                rest,
                            });
                        }
                    }
                    Some("step") => {
                        if !report.json {
                            if let Some(text) = value["text"].as_str() {
                                crate::stop::output(&format!("  {text}"));
                            }
                        }
                    }
                    Some("failed") => {
                        failure = value["error"].as_str().map(str::to_string);
                    }
                    _ => event(&value),
                },
                None if report.json => crate::stop::emit(&line),
                None => crate::stop::output(&line),
            }
        }
        Ok(failure)
    })();
    crate::stop::set_child(None);
    let failure = read?;
    // A stop asked while the child was silent ends here, with the `stopped`
    // class rather than the child's signal.
    crate::stop::check()?;
    let status = child
        .wait()
        .with_context(|| format!("waiting for {shown}"))?;
    if status.success() {
        return Ok(());
    }
    Err(anyhow::anyhow!(match failure {
        Some(error) => format!("{shown} failed: {error}"),
        None => format!("{shown} failed ({status})"),
    }))
}

/// The release `recupdate fetch` left in its cache.
struct Fetched {
    version: String,
    serial: u64,
    folder: PathBuf,
}

/// A release as `recupdate check` names it.
struct Release {
    version: String,
    serial: u64,
}

/// What `recupdate check --json` says.
struct Checked {
    /// The booted root's release.
    installed: Release,
    /// The channel's release when it is newer, or the installed one while it
    /// is only partly installed.
    available: Option<Release>,
    /// The packages of the installed release still to be updated, when
    /// `available` is that release.
    unfinished: Vec<String>,
}

/// Before step 1: `recupdate check --json`, which downloads nothing but the
/// signed channel record.
fn check(recupdate: &Path) -> Result<Checked> {
    let mut command = Command::new(recupdate);
    command
        .args(["check", "--json"])
        .env_remove(LOCK_FD_ENV)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit());
    let shown = format!("{command:?}");
    let output = command
        .output()
        .with_context(|| format!("cannot run {shown}"))?;
    if !output.status.success() {
        return Err(refuse(format!(
            "{shown} failed ({}); nothing was changed. Check the network and the update channel, then run recab update again",
            target_root::status_text(output.status)
        )));
    }
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("{shown} did not print one JSON object"))?;
    let release = |value: &serde_json::Value, what: &str| -> Result<Release> {
        Ok(Release {
            version: value["version"]
                .as_str()
                .ok_or_else(|| refuse(format!("{shown}: '{what}' has no version")))?
                .to_string(),
            serial: value["serial"]
                .as_u64()
                .ok_or_else(|| refuse(format!("{shown}: '{what}' has no serial")))?,
        })
    };
    Ok(Checked {
        installed: release(&report["installed"], "installed")?,
        available: match &report["available"] {
            serde_json::Value::Null => None,
            value => Some(release(value, "available")?),
        },
        unfinished: report["available"]["unfinished"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_string))
            .collect(),
    })
}

/// Step 1: `recupdate fetch --json`; its `done` line names the release. The fetched serial
/// must be the one `check` reported (`wanted`): the check and the fetch are two independent
/// channel downloads, and a fetched release at or below the installed serial would overwrite
/// the other root with nothing newer.
fn fetch(report: Reporter, recupdate: &Path, wanted: u64, reinstall: bool) -> Result<Fetched> {
    let mut command = Command::new(recupdate);
    command.args(["fetch", "--json"]).env_remove(LOCK_FD_ENV);
    if reinstall {
        command.arg("--reinstall");
    }
    let mut done = None;
    run(report, command, |value| {
        if value["event"] == "done" {
            done = Some(value.clone());
        }
    })?;
    let done = done.ok_or_else(|| {
        refuse("recupdate fetch finished without a 'done' line naming the release")
    })?;
    let version = done["version"]
        .as_str()
        .ok_or_else(|| refuse("recupdate fetch's 'done' line has no version"))?
        .to_string();
    let serial = done["serial"]
        .as_u64()
        .ok_or_else(|| refuse("recupdate fetch's 'done' line has no serial"))?;
    if serial != wanted {
        return Err(refuse(format!(
            "recupdate fetch returned release serial {serial}, but the check named serial {wanted}; refusing to write the other root with a release the check did not name"
        )));
    }
    let cache = std::env::var_os("RECUPDATE_CACHE_DIR")
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from(RECUPDATE_CACHE), PathBuf::from);
    Ok(Fetched {
        version,
        serial,
        folder: cache.join(serial.to_string()),
    })
}

/// The unpacked kernel and initramfs; the folder is removed when dropped.
struct BootFiles {
    dir: PathBuf,
}

impl BootFiles {
    fn kernel(&self) -> PathBuf {
        self.dir.join(KERNEL_FILE)
    }

    fn initrd(&self) -> PathBuf {
        self.dir.join(INITRD_FILE)
    }
}

impl Drop for BootFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Cap decompressed bytes of `boot.tar.zst` before SHA-256 verification completes
/// (prevents `/run` tmpfs OOM bomb).
const MAX_BOOT_DECOMPRESSED: u64 = 512 * 1024 * 1024;

struct BoundedReader<R> {
    inner: R,
    read: u64,
    limit: u64,
}

impl<R> BoundedReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            read: 0,
            limit,
        }
    }

    fn into_inner(self) -> R {
        self.inner
    }
}

impl<R: std::io::Read> std::io::Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.read = self.read.saturating_add(n as u64);
            if self.read > self.limit {
                return Err(std::io::Error::other(format!(
                    "decompressed stream exceeded {} byte limit",
                    self.limit
                )));
            }
        }
        Ok(n)
    }
}

/// Check `boot.tar.zst` against the fetched `release.json` and unpack it.
/// The archive holds exactly two regular files at its top level, `vmlinuz`
/// and `initramfs.img` (a `./` prefix and a `.` directory entry are
/// allowed); anything else is refused.
fn unpack_boot(fetched: &Fetched) -> Result<BootFiles> {
    let manifest_path = fetched.folder.join("release.json");
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(&manifest_path)
            .with_context(|| format!("reading '{}'", manifest_path.display()))?,
    )
    .with_context(|| format!("'{}' is not JSON", manifest_path.display()))?;
    if manifest["serial"].as_u64() != Some(fetched.serial) {
        return Err(refuse(format!(
            "'{}' is not release serial {} that recupdate fetched",
            manifest_path.display(),
            fetched.serial
        )));
    }
    let expected = manifest["boot"]["sha256"]
        .as_str()
        .ok_or_else(|| refuse(format!("'{}' has no boot.sha256", manifest_path.display())))?
        .to_ascii_lowercase();
    let archive = fetched.folder.join("boot.tar.zst");

    let files = BootFiles {
        dir: PathBuf::from(BOOT_FILES_DIR),
    };
    match fs::remove_dir_all(&files.dir) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            return Err(
                anyhow::Error::from(err).context(format!("removing '{}'", files.dir.display()))
            );
        }
        _ => {}
    }
    fs::create_dir_all(&files.dir)
        .with_context(|| format!("creating '{}'", files.dir.display()))?;
    let file =
        fs::File::open(&archive).with_context(|| format!("opening '{}'", archive.display()))?;
    let tee = TeeSha256::new(file);
    let decoder = zstd::stream::read::Decoder::with_buffer(std::io::BufReader::with_capacity(
        256 * 1024,
        tee,
    ))
    .with_context(|| format!("reading '{}'", archive.display()))?;
    let bounded = BoundedReader::new(decoder, MAX_BOOT_DECOMPRESSED);
    let mut tar = tar::Archive::new(bounded);
    let mut found = Vec::new();
    for entry in tar
        .entries()
        .with_context(|| format!("reading '{}'", archive.display()))?
    {
        let mut entry = entry.with_context(|| format!("reading '{}'", archive.display()))?;
        let path = entry.path()?.to_string_lossy().into_owned();
        let mut name = path.as_str();
        while let Some(rest) = name.strip_prefix("./") {
            name = rest;
        }
        let name = name.trim_end_matches('/');
        let kind = entry.header().entry_type();
        if (name.is_empty() || name == ".") && kind.is_dir() {
            continue;
        }
        if !(kind.is_file() && [KERNEL_FILE, INITRD_FILE].contains(&name))
            || found.contains(&name.to_string())
        {
            return Err(refuse(format!(
                "'{}' holds '{path}'; it must hold exactly the two files {KERNEL_FILE} and {INITRD_FILE}",
                archive.display()
            )));
        }
        let dest = files.dir.join(name);
        let mut out =
            fs::File::create(&dest).with_context(|| format!("creating '{}'", dest.display()))?;
        std::io::copy(&mut entry, &mut out)
            .with_context(|| format!("unpacking '{name}' from '{}'", archive.display()))?;
        found.push(name.to_string());
    }
    // Verify SHA-256 of the compressed stream in-flight; on mismatch, `files`
    // drops and cleans up BOOT_FILES_DIR.
    let actual = tar
        .into_inner()
        .into_inner()
        .finish()
        .into_inner()
        .drain_and_finish()
        .with_context(|| format!("hashing '{}'", archive.display()))?;
    if actual != expected {
        return Err(refuse(format!(
            "'{}' has SHA-256 {actual}, but release.json says {expected}",
            archive.display()
        )));
    }
    for name in [KERNEL_FILE, INITRD_FILE] {
        if !found.iter().any(|f| f == name) {
            return Err(refuse(format!(
                "'{}' has no {name}; it must hold exactly the two files {KERNEL_FILE} and {INITRD_FILE}",
                archive.display()
            )));
        }
    }
    Ok(files)
}

/// A failure after the other root was changed: the booted root, its entry
/// and the boot default are as they were. A stop asked on the way keeps its
/// `stopped` class instead.
fn other_left(to: Slot, err: anyhow::Error) -> anyhow::Error {
    if error_class(&err) == Some(ErrorClass::Stopped) {
        return err;
    }
    classified(
        ErrorClass::PartialUpdate,
        format!(
            "{err:#}; the booted root, its boot entry and the boot default did not change; \
system accounts the release needs may already be added to this computer's settings. \
Root {to} is half-written and has no boot entry, so it cannot be started; \
run 'recab update' again, or 'recab merge' to go on without the release"
        ),
    )
}

/// Whether this running install is encrypted: its booted root is a LUKS
/// container.
fn encrypted_install(running: &Running) -> Result<bool> {
    let partition = crate::other::device(running.record.uuid(running.booted))?;
    crate::luks::is_luks(&partition)
}

/// `recab update`: see the module documentation.
pub fn update(report: Reporter, options: UpdateOptions) -> Result<Updated> {
    require_root("update")?;
    let running = Running::read()?;
    let lock = running.target.lock()?;
    let (from, to) = (running.booted, running.other());

    let programs = Programs {
        recupdate: resolve("recupdate", "recab update")?,
        recipe: resolve("recipe", "recab update")?,
    };
    let os_name = running.target.os_name()?;
    let record = crate::other_record::read(&running)?;
    let other_is_previous = record
        .as_ref()
        .is_some_and(|r| r.holds == Some(Holds::Previous));
    let previous_is_default = matches!(running.esp.default_slot(), Ok(Some(slot)) if slot == from);
    let updated = |version: String, serial: u64, picked: Option<Picked>| Updated {
        up_to_date: picked.is_none(),
        os_name: os_name.clone(),
        other_is_previous,
        version,
        serial,
        root: to,
        previous: from,
        previous_is_default,
        next_boot: picked.as_ref().map(|p| match p {
            Picked::Next(_) => "picked".to_string(),
            Picked::ChooseInMenu(_) => "choose-in-menu".to_string(),
        }),
        menu: match picked {
            Some(Picked::ChooseInMenu(text)) => Some(text),
            _ => None,
        },
    };

    // Rule 1: nothing newer.
    let checked =
        check(&programs.recupdate).map_err(|err| or_class(err, ErrorClass::StateOrDetection))?;
    let wanted = match checked.available {
        Some(release) => release,
        None if !options.reinstall => {
            return Ok(updated(
                checked.installed.version,
                checked.installed.serial,
                None,
            ));
        }
        None => checked.installed,
    };

    // Rule 2: the other root holds that release already, untouched.
    if !options.reinstall && !options.copy.fresh {
        if let Some(held) = record.as_ref().filter(|r| {
            r.holds == Some(Holds::Update) && r.serial == Some(wanted.serial) && !r.changed_by_hand
        }) {
            let unchanged = match &held.fingerprint {
                Some(recorded) => crate::other_record::current_fingerprint(&running)?
                    .is_some_and(|now| &now == recorded),
                None => false,
            };
            if unchanged && running.esp.bootable(to)? {
                report.note(&format!(
                    "Root {to} already holds release {} (serial {}) and was not changed since; it is picked for the next boot.",
                    wanted.version, wanted.serial
                ));
                let picked = start_once(report, &running, &wanted.version)?;
                return Ok(updated(wanted.version, wanted.serial, Some(picked)));
            }
        }
    }

    // Clashes end the run before the download.
    crate::copy::prepare(&running, &options.copy)?;

    if !checked.unfinished.is_empty() {
        report.note(&format!(
            "Release {} (serial {}) is only partly installed in root {from}: {} still have to be updated. This update finishes it in root {to}.",
            wanted.version,
            wanted.serial,
            checked.unfinished.join(", ")
        ));
    }

    // A stop asked on the way takes effect between the steps; steps 4 and 5
    // hold no check, so a stop asked there finishes the update instead.
    crate::stop::check()?;
    report.step(
        1,
        &format!(
            "Downloading and checking the release ({})",
            programs.recupdate.display()
        ),
    );
    let fetched = fetch(
        report,
        &programs.recupdate,
        wanted.serial,
        options.reinstall,
    )
    .map_err(|err| or_class(err, ErrorClass::StateOrDetection))?;
    let boot = unpack_boot(&fetched).map_err(|err| or_class(err, ErrorClass::StateOrDetection))?;
    // The ESP must hold the new boot files: refuse before anything is
    // copied, removed or written.
    {
        let need = fs::metadata(boot.kernel())
            .and_then(|m| fs::metadata(boot.initrd()).map(|i| m.len() + i.len()))
            .with_context(|| "reading the new boot files for the ESP room check")
            .map_err(|err| or_class(err, ErrorClass::StateOrDetection))?;
        running
            .esp
            .require_esp_room(need)
            .map_err(|err| or_class(err, ErrorClass::StateOrDetection))?;
    }
    // An encrypted install refuses a release whose initramfs cannot unlock
    // it before anything is written: the other root would not boot.
    if encrypted_install(&running)? && !options.allow_initramfs_without_unlock {
        recinit::installed::check_luks_unlock_initramfs(&boot.initrd()).map_err(|err| {
            or_class(
                anyhow!(
                    "This release's initramfs cannot unlock an encrypted root ({err}); the other root would not boot. Nothing was changed. Override: --allow-initramfs-without-unlock"
                ),
                ErrorClass::StateOrDetection,
            )
        })?;
    }
    for note in crate::settings::save_upper(&running.target, fetched.serial)
        .map_err(|err| or_class(err, ErrorClass::StateOrDetection))?
    {
        report.note(&note);
    }

    report.step(2, "Making the other root a copy of the booted root");
    crate::stop::check()?;
    // Looked at again: the download may have taken long.
    let prepared = crate::copy::prepare(&running, &options.copy)?;
    let release = NewRelease {
        version: fetched.version.clone(),
        serial: fetched.serial,
    };
    let how = CopyRun {
        fresh: options.copy.fresh,
        quiet: report.json,
        release: Some(&release),
        ..CopyRun::default()
    };
    let (_, _, mut merge) = crate::copy::fill(&running, &lock, prepared, how)?;
    if let Some(merge) = &mut merge {
        merge.begin_again()?;
    }

    report.step(
        3,
        &format!(
            "Applying the release to the other root ({})",
            programs.recipe.display()
        ),
    );
    crate::stop::check()?;
    let mut command = Command::new(&programs.recipe);
    command
        .args(["--system", "apply-release"])
        .arg(&fetched.folder);
    if options.reinstall {
        command.arg("--reinstall");
    }
    lock.pass_to(&mut command);
    run(report, command, |_| {}).map_err(|err| other_left(to, err))?;
    if let Some(merge) = &merge {
        merge.place_all()?;
    }
    let point = Path::new(OTHER_MOUNT);
    match crate::settings::hidden(&running.target, &point.join("etc")) {
        Ok(entries) => report.hidden_settings(&fetched.version, &entries),
        Err(err) => report.note(&format!(
            "warning: the settings that hide what release {} ships could not be listed ({err:#}); 'recab compare' lists them after the restart",
            fetched.version
        )),
    }
    for note in crate::runtime::apply_by_its_own(point) {
        report.note(&note);
    }

    report.step(4, "Writing the other root's boot files");
    crate::stop::check()?;
    let to_uuid = running.record.uuid(to).to_string();
    running
        .esp
        .install_boot_files(from, to, &to_uuid, &boot.kernel(), &boot.initrd())
        .and_then(|()| running.esp.require_bootable(to))
        // The written entries carry the trial option; the default's must not.
        .and_then(|()| running.esp.reconcile_trial().map(drop))
        .map_err(|err| other_left(to, err))?;
    drop(boot);
    crate::other_record::record_written(
        &running,
        Holds::Update,
        Some(fetched.serial),
    )
    .map_err(|err| {
        classified(
            ErrorClass::PartialUpdate,
            format!(
                "root {to} holds release {} and its boot entries, but recording that failed ({err:#}); \
                 it was not picked for the next boot. Run 'recab boot-other' to start it once",
                fetched.version
            ),
        )
    })?;

    crate::copy::forget(&running)?;

    let picked = start_once(report, &running, &fetched.version)?;
    Ok(updated(fetched.version, fetched.serial, Some(picked)))
}

/// Step 5: the other root's checks, then pick it for the next boot once
/// (or the boot-menu way when the firmware variables cannot be changed).
/// A problem found is a partial update: root `to` holds the release.
fn start_once(
    report: Reporter,
    running: &Running,
    version: &str,
) -> Result<Picked> {
    let to = running.other();
    report.step(5, "Checking the other root and starting it at the next boot, once");
    let partial = |what: String| {
        classified(
            ErrorClass::PartialUpdate,
            format!(
                "root {to} holds release {version} and its boot entries, but {what}; it was not picked for the next boot"
            ),
        )
    };
    let health = crate::proven::check_other(running)
        .map_err(|err| partial(format!("its checks failed ({err:#})")))?;
    for note in &health.notes {
        report.note(note);
    }
    if !health.healthy {
        return Err(partial(format!(
            "its checks found problems: {}. After fixing them, 'recab boot-other' starts it once",
            health.problems.join("; ")
        )));
    }
    pick_other(running).map_err(|err| {
        partial(format!(
            "picking it failed ({err:#}); run 'recab boot-other'"
        ))
    })
}

struct TeeSha256<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> TeeSha256<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
        }
    }

    fn drain_and_finish(mut self) -> std::io::Result<String> {
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = self.read(&mut buf)?;
            if n == 0 {
                break;
            }
        }
        Ok(format!("{:x}", self.hasher.finalize()))
    }
}

impl<R: Read> Read for TeeSha256<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.hasher.update(&buf[..n]);
        }
        Ok(n)
    }
}
