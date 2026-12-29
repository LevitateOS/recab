//! recab's init adapter: wait until startup of the running system finished
//! and say how it ended ([`health`]), for the init system of the distro
//! profile (the `REC_*` fields of its os-release). `recab started` makes the
//! booted root the boot default only when startup finished.
//!
//! systemd and OpenRC are supported.

use anyhow::{Context, Result};
use distro_profile::InitSystem;
use serde::Serialize;
use std::ffi::OsString;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use crate::target::Target;

const SYSTEMCTL: &str = "systemctl";
const RC_STATUS: &str = "rc-status";

/// Seconds `recab started` and `recab health` wait for startup to finish.
pub const STARTUP_TIMEOUT_SECS: u64 = 1800;

/// How startup ended.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Startup {
    /// Startup ran to its end with nothing failed.
    Running,
    /// Startup ran to its end with something failed.
    Failed,
    /// Startup ended in the init's emergency state.
    Emergency,
    /// Still starting when the deadline passed.
    TimedOut,
    /// No verdict: an explicit shutdown or the wait was stopped.
    Inconclusive,
}

/// How startup of the running system ended (`recab health --json`).
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Health {
    /// The schema of this record.
    pub schema_version: u32,
    pub init: InitSystem,
    /// How startup ended.
    pub startup: Startup,
    /// Startup ran to its end, healthy or not (`startup` is `running` or
    /// `failed`).
    pub finished: bool,
    /// The init's own word: systemd's `is-system-running` answer, OpenRC's
    /// softlevel, or `timed out`.
    pub state: String,
    /// The units or services that failed (and, on OpenRC, crashed daemons),
    /// sorted, by bare name; listed even when startup did not finish, on
    /// OpenRC with those still starting when the time ran out.
    pub failed: Vec<String>,
    /// Why the failed units or services could not be listed; `None` when
    /// `failed` is the whole list. An unreadable list proves nothing, so
    /// `recab started` counts it as a new failure.
    pub failed_unlisted: Option<String>,
}

impl Health {
    fn new(init: InitSystem, startup: Startup, state: String, listed: Listed) -> Self {
        let (mut failed, failed_unlisted) = listed;
        failed.sort();
        failed.dedup();
        let finished = matches!(startup, Startup::Running | Startup::Failed);
        Self {
            schema_version: 2,
            init,
            startup,
            finished,
            state,
            failed,
            failed_unlisted,
        }
    }

    /// How startup ended, in words, for a wait of at most `timeout`.
    pub fn describe(&self, timeout: Duration) -> String {
        let how = match self.startup {
            Startup::Running => "finished starting".to_string(),
            Startup::Failed => format!("finished starting in state '{}'", self.state),
            Startup::Emergency => format!("ended in the init's emergency state '{}'", self.state),
            Startup::TimedOut => format!("did not finish starting within {}s", timeout.as_secs()),
            Startup::Inconclusive => format!("ended without a verdict ('{}')", self.state),
        };
        let how = if self.failed.is_empty() {
            how
        } else {
            format!("{how} (failed: {})", self.failed.join(", "))
        };
        match &self.failed_unlisted {
            Some(why) => format!("{how} (the failed services could not be listed: {why})"),
            None => how,
        }
    }
}

/// The word `state` takes when the deadline passed.
const TIMED_OUT: &str = "timed out";

/// Wait until startup of the system `target` runs finished, at most
/// `timeout`, and name what failed.
pub(crate) fn health(target: &Target, timeout: Duration) -> Result<Health> {
    let init = target.init()?;
    let _signals = AssessmentSignals::new()?;
    let deadline = Instant::now() + timeout;
    let result = match init {
        InitSystem::Systemd => systemd_startup(SYSTEMCTL, deadline),
        InitSystem::Openrc => openrc_startup(target, deadline),
    };
    match result {
        Err(_) if CANCELLED.load(Ordering::Relaxed) => Ok(Health::new(
            init,
            Startup::Inconclusive,
            "assessment stopped for shutdown".into(),
            (vec![], None),
        )),
        Err(e) if e.is::<AssessmentTimeout>() => Ok(Health::new(
            init,
            Startup::TimedOut,
            TIMED_OUT.into(),
            (vec![], None),
        )),
        other => other,
    }
}

#[derive(Debug)]
struct AssessmentTimeout;
impl std::fmt::Display for AssessmentTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("health assessment deadline exceeded")
    }
}
impl std::error::Error for AssessmentTimeout {}
static CANCELLED: AtomicBool = AtomicBool::new(false);
static CANCEL_PIPE_RD: AtomicI32 = AtomicI32::new(-1);
static CANCEL_PIPE_WR: AtomicI32 = AtomicI32::new(-1);

extern "C" fn cancel_assessment(_: libc::c_int) {
    CANCELLED.store(true, Ordering::Relaxed);
    let fd = CANCEL_PIPE_WR.load(Ordering::Relaxed);
    if fd >= 0 {
        let b = [1u8];
        unsafe {
            libc::write(fd, b.as_ptr().cast(), 1);
        }
    }
}

struct AssessmentSignals(Vec<(libc::c_int, libc::sigaction)>, [libc::c_int; 2]);
impl AssessmentSignals {
    fn new() -> Result<Self> {
        CANCELLED.store(false, Ordering::Relaxed);
        let mut pipe_fds = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } == 0 {
            CANCEL_PIPE_RD.store(pipe_fds[0], Ordering::Relaxed);
            CANCEL_PIPE_WR.store(pipe_fds[1], Ordering::Relaxed);
        }
        let mut guard = Self(vec![], pipe_fds);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            let mut old = action;
            action.sa_sigaction = cancel_assessment as *const () as usize;
            unsafe {
                libc::sigemptyset(&mut action.sa_mask);
            }
            if unsafe { libc::sigaction(signal, &action, &mut old) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            guard.0.push((signal, old));
        }
        Ok(guard)
    }
}
impl Drop for AssessmentSignals {
    fn drop(&mut self) {
        for (signal, old) in &self.0 {
            unsafe {
                libc::sigaction(*signal, old, std::ptr::null_mut());
            }
        }
        CANCEL_PIPE_RD.store(-1, Ordering::Relaxed);
        CANCEL_PIPE_WR.store(-1, Ordering::Relaxed);
        for fd in self.1 {
            if fd >= 0 {
                unsafe {
                    libc::close(fd);
                }
            }
        }
    }
}
fn within(deadline: Instant) -> Result<()> {
    anyhow::ensure!(
        !CANCELLED.load(Ordering::Relaxed),
        "health assessment stopped for shutdown"
    );
    if Instant::now() >= deadline {
        return Err(AssessmentTimeout.into());
    }
    Ok(())
}

// Drain both pipes without blocking, including after the leader exits: a child
// may still own a pipe. Kill the whole helper group and reap on every exit path.
struct Helper(std::process::Child);
impl Drop for Helper {
    fn drop(&mut self) {
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGKILL);
        }
        let _ = self.0.wait();
    }
}
fn assess(command: &mut Command, deadline: Instant) -> Result<std::process::Output> {
    within(deadline)?;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut helper = Helper(
        command
            .spawn()
            .with_context(|| format!("running {command:?}"))?,
    );
    let mut stdout = helper.0.stdout.take().unwrap();
    let mut stderr = helper.0.stderr.take().unwrap();
    for fd in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    let mut out = vec![];
    let mut err = vec![];
    let mut closed = [false; 2];
    loop {
        within(deadline)?;
        for (index, stream, bytes) in [
            (0, &mut stdout as &mut dyn Read, &mut out),
            (1, &mut stderr as &mut dyn Read, &mut err),
        ] {
            let mut buf = [0u8; 8192];
            // Bound each pass so noisy output cannot starve the deadline.
            for _ in 0..16 {
                match stream.read(&mut buf) {
                    Ok(0) => {
                        closed[index] = true;
                        break;
                    }
                    Ok(n) => {
                        bytes.extend_from_slice(&buf[..n]);
                        anyhow::ensure!(
                            bytes.len() <= 1024 * 1024,
                            "health helper output exceeds 1 MiB"
                        );
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        if let Some(status) = helper.0.try_wait()? {
            if closed == [true, true] {
                return Ok(std::process::Output {
                    status,
                    stdout: out,
                    stderr: err,
                });
            }
        }
        // With both pipes closed nothing wakes the poll when the helper ends.
        let step = if closed == [true, true] { 10 } else { 1000 };
        let wait_ms = Duration::from_millis(step)
            .min(deadline.saturating_duration_since(Instant::now()))
            .as_millis() as libc::c_int;
        let cancel_fd = CANCEL_PIPE_RD.load(Ordering::Relaxed);
        let mut pfds = [
            libc::pollfd {
                fd: if closed[0] { -1 } else { stdout.as_raw_fd() },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if closed[1] { -1 } else { stderr.as_raw_fd() },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: cancel_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        unsafe {
            libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, wait_ms.max(1));
        }
    }
}

/// Only an explicit shutdown state has no verdict. An unreachable init or an
/// unrecognized answer is an error.
fn systemd_startup(systemctl: &str, deadline: Instant) -> Result<Health> {
    let out = assess(
        Command::new(systemctl).args(["is-system-running", "--wait"]),
        deadline,
    )?;
    let answer = std::str::from_utf8(&out.stdout)?.trim();
    let startup = match answer {
        "running" if out.status.success() => Startup::Running,
        "degraded" => Startup::Failed,
        "maintenance" => Startup::Emergency,
        "stopping" => {
            return Ok(Health::new(
                InitSystem::Systemd,
                Startup::Inconclusive,
                answer.into(),
                (vec![], None),
            ));
        }
        _ => anyhow::bail!(
            "systemctl health assessment failed ({}): {} {}",
            out.status,
            answer,
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    };
    let failed = listed(systemd_failed_units(systemctl, deadline));
    let startup = if startup == Startup::Running && (!failed.0.is_empty() || failed.1.is_some()) {
        Startup::Failed
    } else {
        startup
    };
    Ok(Health::new(
        InitSystem::Systemd,
        startup,
        answer.into(),
        failed,
    ))
}
fn systemd_failed_units(systemctl: &str, deadline: Instant) -> Result<Vec<String>> {
    let out = assess(
        Command::new(systemctl).args([
            "list-units",
            "--failed",
            "--no-legend",
            "--plain",
            "--no-pager",
        ]),
        deadline,
    )?;
    anyhow::ensure!(
        out.status.success(),
        "systemctl list-units failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(std::str::from_utf8(&out.stdout)?
        .lines()
        .filter_map(|line| line.split_whitespace().next().map(str::to_string))
        .collect())
}

/// Startup has finished when the default runlevel is entered, no service is
/// starting, and the `openrc` process that runs the runlevel has exited.
/// It failed when a service failed to start, and ended in the emergency
/// state in the single-user runlevel. OpenRC's state directory holds the
/// runlevel being entered (`softlevel`) and one entry per service in each
/// state (`starting/`, `failed/`).
fn openrc_startup(target: &Target, deadline: Instant) -> Result<Health> {
    let init = InitSystem::Openrc;
    let dir = &target.openrc_dir;
    let inotify_fd = unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if fd >= 0 {
            if let Ok(c_dir) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) {
                let _ = libc::inotify_add_watch(
                    fd,
                    c_dir.as_ptr(),
                    libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE,
                );
            }
            if let Ok(c_start) =
                std::ffi::CString::new(dir.join("starting").as_os_str().as_encoded_bytes())
            {
                let _ = libc::inotify_add_watch(
                    fd,
                    c_start.as_ptr(),
                    libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_CREATE,
                );
            }
            Some(fd)
        } else {
            None
        }
    };
    struct InotifyGuard(Option<libc::c_int>);
    impl Drop for InotifyGuard {
        fn drop(&mut self) {
            if let Some(fd) = self.0 {
                unsafe {
                    libc::close(fd);
                }
            }
        }
    }
    let _inotify = InotifyGuard(inotify_fd);
    let mut backoff = Duration::from_millis(50);
    loop {
        if !CANCELLED.load(Ordering::Relaxed) && Instant::now() >= deadline {
            return Ok(openrc_timed_out(target));
        }
        within(deadline)?;
        let level = target_root::read_optional(&dir.join("softlevel"))?.unwrap_or_default();
        let level = level.trim().to_string();
        let startup = match level.as_str() {
            "default"
                if target_root::dir_names(&dir.join("starting"))?.is_empty()
                    && !openrc_running(target)? =>
            {
                let failed = listed(openrc_failed(target, deadline));
                let startup = if failed.0.is_empty() && failed.1.is_none() {
                    Startup::Running
                } else {
                    Startup::Failed
                };
                return Ok(Health::new(init, startup, level, failed));
            }
            "single" => Some(Startup::Emergency),
            "shutdown" | "reboot" => Some(Startup::Inconclusive),
            _ => None,
        };
        if let Some(startup) = startup {
            return Ok(Health::new(
                init,
                startup,
                level,
                if startup == Startup::Inconclusive {
                    (vec![], None)
                } else {
                    listed(openrc_failed(target, deadline))
                },
            ));
        }
        let step = if inotify_fd.is_some() {
            Duration::from_millis(200)
        } else {
            backoff
        };
        let wait_ms = step
            .min(deadline.saturating_duration_since(Instant::now()))
            .as_millis() as libc::c_int;
        let cancel_fd = CANCEL_PIPE_RD.load(Ordering::Relaxed);
        let mut pfds = [
            libc::pollfd {
                fd: cancel_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: inotify_fd.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        if cancel_fd >= 0 || inotify_fd.is_some() {
            unsafe {
                libc::poll(pfds.as_mut_ptr(), 2, wait_ms.max(1));
            }
            if let Some(fd) = inotify_fd {
                if pfds[1].revents & libc::POLLIN != 0 {
                    let mut drain = [0u8; 512];
                    while unsafe { libc::read(fd, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
                }
            }
        } else {
            std::thread::sleep(step.min(deadline.saturating_duration_since(Instant::now())));
        }
        backoff = (backoff * 2).min(Duration::from_millis(200));
    }
}

/// Startup did not finish in time: what failed, and what is still starting.
fn openrc_timed_out(target: &Target) -> Health {
    // The deadline has passed: listing has a short one of its own.
    let deadline = Instant::now() + Duration::from_secs(30);
    let (mut failed, mut unlisted) = listed(openrc_failed(target, deadline));
    match target_root::dir_names(&target.openrc_dir.join("starting")) {
        Ok(names) => failed.extend(names.iter().map(|n| n.to_string_lossy().into_owned())),
        Err(err) => unlisted = unlisted.or(Some(err.to_string())),
    }
    Health::new(
        InitSystem::Openrc,
        Startup::TimedOut,
        TIMED_OUT.to_string(),
        (failed, unlisted),
    )
}

/// The failed services, and why they could not be listed.
type Listed = (Vec<String>, Option<String>);

/// The failed services; when they cannot be listed, none and the reason:
/// an unreadable list is not a healthy one (`recab started` holds the
/// default back on it).
fn listed(result: Result<Vec<String>>) -> Listed {
    match result {
        Ok(failed) => (failed, None),
        Err(err) => {
            eprintln!("recab: warning: listing the failed services failed: {err:#}");
            (Vec::new(), Some(format!("{err:#}")))
        }
    }
}

/// The service names in `dir` (a runlevel or an OpenRC state directory).
fn service_names(dir: &Path) -> Result<Vec<String>> {
    Ok(target_root::dir_names(dir)?
        .into_iter()
        .map(|name| name.to_string_lossy().into_owned())
        .collect())
}

/// The runlevels a boot starts.
const BOOT_RUNLEVELS: [&str; 3] = ["sysinit", "boot", "default"];

/// Services that failed to start: each service of the boot runlevels that is neither
/// started nor inactive, those OpenRC still marks failed, and daemons `rc-status`
/// reports crashed. OpenRC empties `failed/` when the runlevel's `openrc` exits, which
/// is when startup counts as finished, so the runlevels are what tells.
fn openrc_failed(target: &Target, deadline: Instant) -> Result<Vec<String>> {
    let dir = &target.openrc_dir;
    let mut up = service_names(&dir.join("started"))?;
    up.extend(service_names(&dir.join("inactive"))?);
    let mut failed: Vec<String> = service_names(&dir.join("failed"))?;
    for level in BOOT_RUNLEVELS {
        for name in service_names(&target.runlevels_dir.join(level))? {
            if !up.contains(&name) && !failed.contains(&name) {
                failed.push(name);
            }
        }
    }
    // rc-status --crashed exits 1 with no output when no daemon crashed,
    // and 0 when it lists crashed services (OpenRC's documented contract).
    // A missing binary, signal, unexpected status or diagnostic is an error.
    let out = assess(Command::new(RC_STATUS).arg("--crashed"), deadline)?;
    let crashed = String::from_utf8_lossy(&out.stdout);
    let no_crashes =
        out.status.code() == Some(1) && crashed.trim().is_empty() && out.stderr.is_empty();
    if (!out.status.success() && !no_crashes) || !out.stderr.is_empty() {
        anyhow::bail!(
            "'{} --crashed' failed ({}): {}",
            RC_STATUS,
            target_root::status_text(out.status),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    failed.extend(crashed.split_whitespace().map(str::to_string));
    // localmount counts as started also when a mount of /etc/fstab failed
    // (unless critical_mounts names it), so the mounts are looked at.
    if !failed.iter().any(|name| name == "localmount") && local_mount_missing(target)? {
        failed.push("localmount".to_string());
    }
    Ok(failed)
}

/// The filesystem types OpenRC's localmount leaves to others, and swap.
const NOT_LOCAL_TYPES: [&str; 18] = [
    "afs",
    "ceph",
    "cifs",
    "coda",
    "davfs",
    "fuse",
    "fuse.glusterfs",
    "fuse.sshfs",
    "gfs",
    "glusterfs",
    "lustre",
    "ncpfs",
    "nfs",
    "nfs4",
    "ocfs2",
    "shfs",
    "smbfs",
    "swap",
];

/// A local filesystem that /etc/fstab mounts at boot, and does not mark as
/// one that may be missing, is not mounted.
fn local_mount_missing(target: &Target) -> Result<bool> {
    let fstab = target_root::read_optional(&target.root.join("etc/fstab"))?.unwrap_or_default();
    let table = target.mount_table()?;
    Ok(fstab.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [spec, point, fstype, rest @ ..] = fields.as_slice() else {
            return false;
        };
        let optional = rest.first().is_some_and(|options| {
            options
                .split(',')
                .any(|o| matches!(o, "noauto" | "nofail" | "_netdev"))
        });
        if spec.starts_with('#') || optional || NOT_LOCAL_TYPES.contains(fstype) {
            return false;
        }
        let point = PathBuf::from(OsString::from_vec(target_root::unescape_octal(point)));
        if !point.is_absolute() {
            return false;
        }
        // The mount table names where a link points; resolve relative to target.root
        // so non-"/" targets are checked accurately.
        let resolved = if target.root == Path::new("/") {
            std::fs::canonicalize(&point).unwrap_or(point)
        } else {
            let rel = point.strip_prefix("/").unwrap_or(&point);
            let joined = target.root.join(rel);
            std::fs::canonicalize(&joined)
                .ok()
                .and_then(|p| p.strip_prefix(&target.root).ok().map(|r| Path::new("/").join(r)))
                .unwrap_or(point)
        };
        !table.iter().any(|mount| mount.mount_point == resolved)
    }))
}

/// An `openrc` process (running a runlevel) exists.
fn openrc_running(target: &Target) -> Result<bool> {
    for name in target_root::dir_names(&target.proc_dir)? {
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        // A process that exited since the listing has no comm any more.
        let comm = target_root::read_optional(&target.proc_dir.join(&name).join("comm"));
        match comm {
            Ok(Some(comm)) if comm.trim() == "openrc" => return Ok(true),
            Ok(_) => {}
            Err(err) if err.raw_os_error() == Some(libc::ESRCH) => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(false)
}

/// Ask for a clean restart without waiting for it: systemd's, or the
/// `reboot` of busybox init or OpenRC.
pub(crate) fn reboot(init: InitSystem) -> Result<()> {
    let mut command = match init {
        InitSystem::Systemd => {
            let mut command = Command::new(SYSTEMCTL);
            command.args(["--no-block", "reboot"]);
            command
        }
        InitSystem::Openrc => Command::new("reboot"),
    };
    target_root::run(&mut command)?;
    Ok(())
}
