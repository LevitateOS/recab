//! `recab enter`: run a shell or command inside the already-mounted other
//! root (`/run/recab/other`) using a private mount namespace (`CLONE_NEWNS` +
//! `MS_REC | MS_PRIVATE`). Every mount disappears automatically when the
//! entered process exits or is killed, so nothing ever leaks onto the host.
//!
//! - The other root is writable by default (matching REQ-2: the other root is
//!   open). In writable mode recab holds `/run/lock/recab.lock` for the
//!   session, disables shell history (`HISTFILE=/dev/null`, `LESSHISTFILE=-`),
//!   and compares the ext4 journal mark before and after so `other-health.json`
//!   and `fell-back-since.json` are invalidated only if something was written.
//! - With `--read-only`, no lock is taken and the private bind of the other
//!   root is remounted read-only so `by_hand_checked` stays intact.
//! - `/etc` is the other root's own shipped `/etc`; `/var` and `/home` are not
//!   mounted. Only `--net` adds a read-only bind of the host's
//!   `/etc/resolv.conf` (onto `/run/NetworkManager/resolv.conf` inside the
//!   private `/run` tmpfs when `etc/resolv.conf` symlinks there, or onto
//!   `etc/resolv.conf` when it is a regular file).

use anyhow::{Context, Result};
use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::ab::Running;
use crate::error::refuse;
use crate::filesystem::Root;
use crate::other::OTHER_MOUNT;
use crate::runtime::NM_RESOLV;
use crate::target::require_root;
use crate::written::Mark;

/// Options for `recab enter`.
#[derive(Debug, Clone, Default)]
pub struct EnterOptions {
    /// Remount the private bind read-only and take no lock.
    pub read_only: bool,
    /// Bind the host's `/etc/resolv.conf` read-only into the private view.
    pub net: bool,
    /// Program and arguments to run; empty starts `/bin/bash` (or `/bin/sh`).
    pub command: Vec<String>,
}

#[derive(Clone, Copy)]
enum ResolvMode {
    None,
    RunNm,
    EtcFile,
}

/// Resolve a bare command name inside `other_point` across the sanitized
/// PATH so the child can call async-signal-safe `execve` instead of `execvpe`.
fn resolve_program(other_point: &Path, name: &str) -> Result<String> {
    if name.contains('/') {
        return Ok(name.to_string());
    }
    let root = Root::open(other_point)?;
    for dir in ["usr/sbin", "usr/bin", "sbin", "bin"] {
        let rel = Path::new(dir).join(name);
        let is_exec = root
            .open_resolved(&rel)
            .ok()
            .flatten()
            .and_then(|file| file.metadata().ok())
            .is_some_and(|meta| {
                use std::os::unix::fs::PermissionsExt;
                meta.is_file() && meta.permissions().mode() & 0o111 != 0
            });
        if is_exec {
            return Ok(format!("/{dir}/{name}"));
        }
    }
    Err(refuse(format!(
        "command '{name}' was not found in /usr/sbin, /usr/bin, /sbin or /bin of the other root"
    )))
}

/// Pre-allocated C strings and flags prepared in the parent before `fork` so
/// the child runs only async-signal-safe syscalls.
struct ChildPlan {
    parent_pid: libc::pid_t,
    other: CString,
    other_dev: CString,
    other_proc: CString,
    other_sys: CString,
    other_run: CString,
    other_tmp: CString,
    other_run_nm: CString,
    other_run_nm_resolv: CString,
    other_etc_resolv: CString,
    host_resolv: CString,
    read_only: bool,
    resolv: ResolvMode,
    program: CString,
    argv: Vec<CString>,
    envp: Vec<CString>,
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .with_context(|| format!("path '{}' contains a NUL byte", path.display()))
}

fn c_str(s: &str) -> Result<CString> {
    CString::new(s).with_context(|| format!("argument '{s}' contains a NUL byte"))
}

fn detect_resolv(other_point: &Path) -> ResolvMode {
    let host = Path::new("/etc/resolv.conf");
    if !host.exists() {
        eprintln!("recab: warning: --net requested, but /etc/resolv.conf does not exist on the host");
        return ResolvMode::None;
    }
    let Ok(root) = Root::open(other_point) else {
        return ResolvMode::None;
    };
    let rel = Path::new("etc/resolv.conf");
    match root.file_type(rel) {
        Ok(Some(libc::S_IFLNK)) => {
            if let Ok(entry) = root.entry(rel, false) {
                if let Ok(target) = entry.read_link() {
                    if target == Path::new(NM_RESOLV)
                        || crate::runtime::names_target(&target, "/etc", NM_RESOLV)
                    {
                        return ResolvMode::RunNm;
                    }
                    eprintln!(
                        "recab: warning: --net: /etc/resolv.conf in the other root links to '{}', not '{NM_RESOLV}'; leaving it unchanged",
                        target.display()
                    );
                    return ResolvMode::None;
                }
            }
            ResolvMode::None
        }
        Ok(Some(libc::S_IFREG)) => ResolvMode::EtcFile,
        Ok(Some(_)) => {
            eprintln!("recab: warning: --net: /etc/resolv.conf in the other root is not a regular file or supported symlink; leaving it unchanged");
            ResolvMode::None
        }
        Ok(None) => {
            eprintln!("recab: warning: --net: /etc/resolv.conf does not exist in the other root; leaving it unchanged");
            ResolvMode::None
        }
        Err(err) => {
            eprintln!("recab: warning: --net: could not inspect /etc/resolv.conf in the other root: {err:#}");
            ResolvMode::None
        }
    }
}

fn pick_shell(other_point: &Path) -> String {
    let bash = "/bin/bash";
    let is_exec = Root::open(other_point)
        .ok()
        .and_then(|root| root.open_resolved(Path::new("bin/bash")).ok().flatten())
        .and_then(|file| file.metadata().ok())
        .is_some_and(|meta| {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        });
    if is_exec {
        bash.to_string()
    } else {
        "/bin/sh".to_string()
    }
}

fn pass_terminal_env(envp: &mut Vec<CString>) {
    if let Some(val) = std::env::var_os("TERM").and_then(|v| v.into_string().ok()) {
        if let Ok(entry) = CString::new(format!("TERM={val}")) {
            envp.push(entry);
        }
    }
    if let Some(val) = std::env::var_os("LANG").and_then(|v| v.into_string().ok()) {
        if let Ok(entry) = CString::new(format!("LANG={val}")) {
            envp.push(entry);
        }
    }
}

fn refuse_if_under_way(running: &Running) -> Result<()> {
    let record = crate::other_record::read(running)?;
    if let Some(write) = crate::other_record::under_way(running, record.as_ref()) {
        let what = match write.what {
            crate::other_record::WriteKind::Copy => "copy",
            crate::other_record::WriteKind::Update => "update",
            crate::other_record::WriteKind::Recipe => "Recipe change",
        };
        let state = match write.running {
            Some(true) => "is running",
            Some(false) => "did not finish",
            None => "is not recorded as finished",
        };
        return Err(refuse(format!(
            "cannot enter root {}: a {what} into it {state}. Wait for it to finish or complete it first",
            running.other()
        )));
    }
    Ok(())
}

/// Write a static diagnostic directly to stderr (async-signal-safe).
unsafe fn write_err(msg: &[u8]) {
    let _ = unsafe { libc::write(libc::STDERR_FILENO, msg.as_ptr().cast(), msg.len()) };
}

unsafe fn do_mount(
    source: *const libc::c_char,
    target: *const libc::c_char,
    fstype: *const libc::c_char,
    flags: libc::c_ulong,
    data: *const libc::c_void,
    err_msg: &[u8],
) -> bool {
    if unsafe { libc::mount(source, target, fstype, flags, data) } != 0 {
        unsafe { write_err(err_msg) };
        return false;
    }
    true
}

unsafe fn run_child(plan: &ChildPlan) -> ! {
    // Die immediately if the parent dies so recab.lock is never dropped while
    // this child still holds access to the unlocked other root.
    let _ = unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) };
    if unsafe { libc::getppid() } != plan.parent_pid {
        unsafe { libc::_exit(126) };
    }
    if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
        unsafe { write_err(b"recab enter: unshare(CLONE_NEWNS) failed\n") };
        unsafe { libc::_exit(126) };
    }
    let null: *const libc::c_char = std::ptr::null();
    let null_data: *const libc::c_void = std::ptr::null();
    let root_slash = c"/".as_ptr();
    if !unsafe {
        do_mount(
            null,
            root_slash,
            null,
            libc::MS_REC | libc::MS_PRIVATE,
            null_data,
            b"recab enter: making mount tree private failed\n",
        )
    } {
        unsafe { libc::_exit(126) };
    }
    let other = plan.other.as_ptr();
    if !unsafe {
        do_mount(
            other,
            other,
            null,
            libc::MS_BIND,
            null_data,
            b"recab enter: binding the other root onto itself failed\n",
        )
    } {
        unsafe { libc::_exit(126) };
    }
    if plan.read_only
        && !unsafe {
            do_mount(
                null,
                other,
                null,
                libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY,
                null_data,
                b"recab enter: remounting the private bind read-only failed\n",
            )
        }
    {
        unsafe { libc::_exit(126) };
    }
    if !unsafe {
        do_mount(
            c"/dev".as_ptr(),
            plan.other_dev.as_ptr(),
            null,
            libc::MS_BIND | libc::MS_REC,
            null_data,
            b"recab enter: binding /dev failed\n",
        )
    } {
        unsafe { libc::_exit(126) };
    }
    if !unsafe {
        do_mount(
            c"/proc".as_ptr(),
            plan.other_proc.as_ptr(),
            null,
            libc::MS_BIND | libc::MS_REC,
            null_data,
            b"recab enter: binding /proc failed\n",
        )
    } {
        unsafe { libc::_exit(126) };
    }
    if !unsafe {
        do_mount(
            c"/sys".as_ptr(),
            plan.other_sys.as_ptr(),
            null,
            libc::MS_BIND | libc::MS_REC,
            null_data,
            b"recab enter: binding /sys failed\n",
        )
    } {
        unsafe { libc::_exit(126) };
    }
    // Best-effort read-only remount on the /sys bind itself.
    let _ = unsafe {
        libc::mount(
            null,
            plan.other_sys.as_ptr(),
            null,
            libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY,
            null_data,
        )
    };
    if !unsafe {
        do_mount(
            c"tmpfs".as_ptr(),
            plan.other_run.as_ptr(),
            c"tmpfs".as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV,
            c"mode=0755".as_ptr().cast(),
            b"recab enter: mounting private /run tmpfs failed\n",
        )
    } {
        unsafe { libc::_exit(126) };
    }
    if !unsafe {
        do_mount(
            c"tmpfs".as_ptr(),
            plan.other_tmp.as_ptr(),
            c"tmpfs".as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV,
            c"mode=1777".as_ptr().cast(),
            b"recab enter: mounting private /tmp tmpfs failed\n",
        )
    } {
        unsafe { libc::_exit(126) };
    }
    match plan.resolv {
        ResolvMode::None => {}
        ResolvMode::RunNm => {
            if unsafe { libc::mkdir(plan.other_run_nm.as_ptr(), 0o755) } != 0 {
                unsafe { write_err(b"recab enter: creating /run/NetworkManager failed\n") };
                unsafe { libc::_exit(126) };
            }
            let fd = unsafe {
                libc::open(
                    plan.other_run_nm_resolv.as_ptr(),
                    libc::O_CREAT | libc::O_WRONLY,
                    0o644,
                )
            };
            if fd < 0 {
                unsafe {
                    write_err(b"recab enter: creating /run/NetworkManager/resolv.conf failed\n")
                };
                unsafe { libc::_exit(126) };
            }
            unsafe { libc::close(fd) };
            if !unsafe {
                do_mount(
                    plan.host_resolv.as_ptr(),
                    plan.other_run_nm_resolv.as_ptr(),
                    null,
                    libc::MS_BIND,
                    null_data,
                    b"recab enter: binding /etc/resolv.conf into /run/NetworkManager failed\n",
                )
            } || !unsafe {
                do_mount(
                    null,
                    plan.other_run_nm_resolv.as_ptr(),
                    null,
                    libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY,
                    null_data,
                    b"recab enter: making bound resolv.conf read-only failed\n",
                )
            } {
                unsafe { libc::_exit(126) };
            }
        }
        ResolvMode::EtcFile => {
            if !unsafe {
                do_mount(
                    plan.host_resolv.as_ptr(),
                    plan.other_etc_resolv.as_ptr(),
                    null,
                    libc::MS_BIND,
                    null_data,
                    b"recab enter: binding /etc/resolv.conf failed\n",
                )
            } || !unsafe {
                do_mount(
                    null,
                    plan.other_etc_resolv.as_ptr(),
                    null,
                    libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY,
                    null_data,
                    b"recab enter: making bound resolv.conf read-only failed\n",
                )
            } {
                unsafe { libc::_exit(126) };
            }
        }
    }
    if unsafe { libc::chroot(other) } != 0 {
        unsafe { write_err(b"recab enter: chroot failed\n") };
        unsafe { libc::_exit(126) };
    }
    if unsafe { libc::chdir(root_slash) } != 0 {
        unsafe { write_err(b"recab enter: chdir(/) failed\n") };
        unsafe { libc::_exit(126) };
    }

    // Build pointer arrays on the stack from pre-allocated CStrings (no malloc).
    const MAX_PTRS: usize = 256;
    if plan.argv.len() + 1 > MAX_PTRS || plan.envp.len() + 1 > MAX_PTRS {
        // Fallback for very long argv: execve only needs non-allocating slices.
        unsafe { write_err(b"recab enter: too many arguments\n") };
        unsafe { libc::_exit(126) };
    }
    let mut argv_ptrs = [std::ptr::null::<libc::c_char>(); MAX_PTRS];
    for (i, arg) in plan.argv.iter().enumerate() {
        argv_ptrs[i] = arg.as_ptr();
    }
    let mut envp_ptrs = [std::ptr::null::<libc::c_char>(); MAX_PTRS];
    for (i, var) in plan.envp.iter().enumerate() {
        envp_ptrs[i] = var.as_ptr();
    }
    // `plan.program` was resolved inside the other root by the parent.
    unsafe {
        libc::execve(
            plan.program.as_ptr(),
            argv_ptrs.as_ptr().cast(),
            envp_ptrs.as_ptr().cast(),
        );
    }
    unsafe { write_err(b"recab enter: exec failed\n") };
    unsafe { libc::_exit(127) };
}

/// Run a shell or command inside the already-mounted other root, returning
/// the child's exit status (or `128 + signal`).
pub fn enter(options: EnterOptions) -> Result<i32> {
    require_root("enter")?;
    let running = Running::read()?;
    let other_point = running.other_mount()?.ok_or_else(|| {
        refuse(format!(
            "root {} is not mounted at {OTHER_MOUNT}; 'recab enter' only enters an already-mounted other root",
            running.other()
        ))
    })?;
    let _lock = if options.read_only {
        refuse_if_under_way(&running)?;
        None
    } else {
        let lock = running.target.lock()?;
        refuse_if_under_way(&running)?;
        Some(lock)
    };
    let before_mark = if options.read_only {
        None
    } else {
        Mark::take(&other_point)
    };

    let resolv = if options.net {
        detect_resolv(&other_point)
    } else {
        ResolvMode::None
    };

    let (program_str, argv_strs) = if options.command.is_empty() {
        let shell = pick_shell(&other_point);
        (shell.clone(), vec![shell])
    } else {
        let resolved = resolve_program(&other_point, &options.command[0])?;
        (resolved, options.command.clone())
    };
    if argv_strs.len() >= 256 {
        return Err(refuse("too many arguments for 'recab enter' (max 255)"));
    }

    let mut envp = vec![
        c_str("PATH=/usr/sbin:/usr/bin:/sbin:/bin")?,
        c_str("HOME=/root")?,
        c_str("HISTFILE=/dev/null")?,
        c_str("LESSHISTFILE=-")?,
        c_str(&format!("RECAB_ENTER_ROOT={}", running.other()))?,
    ];
    pass_terminal_env(&mut envp);

    let argv = argv_strs
        .iter()
        .map(|s| c_str(s))
        .collect::<Result<Vec<_>>>()?;

    let plan = ChildPlan {
        parent_pid: unsafe { libc::getpid() },
        other: c_path(&other_point)?,
        other_dev: c_path(&other_point.join("dev"))?,
        other_proc: c_path(&other_point.join("proc"))?,
        other_sys: c_path(&other_point.join("sys"))?,
        other_run: c_path(&other_point.join("run"))?,
        other_tmp: c_path(&other_point.join("tmp"))?,
        other_run_nm: c_path(&other_point.join("run/NetworkManager"))?,
        other_run_nm_resolv: c_path(&other_point.join("run/NetworkManager/resolv.conf"))?,
        other_etc_resolv: c_path(&other_point.join("etc/resolv.conf"))?,
        host_resolv: c_path(Path::new(OsStr::new("/etc/resolv.conf")))?,
        read_only: options.read_only,
        resolv,
        program: c_str(&program_str)?,
        argv,
        envp,
    };

    // Invalidate cached health upfront on writable entry so even a SIGKILL
    // mid-session cannot leave a stale healthy result behind.
    if !options.read_only {
        crate::proven::forget_health();
    }
    // Ignore SIGINT/SIGQUIT/SIGTERM in the parent while waiting so signals go
    // to the entered process without dropping the lock early.
    let old_int = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
    let old_quit = unsafe { libc::signal(libc::SIGQUIT, libc::SIG_IGN) };
    let old_term = unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        let err = std::io::Error::last_os_error();
        unsafe {
            libc::signal(libc::SIGINT, old_int);
            libc::signal(libc::SIGQUIT, old_quit);
            libc::signal(libc::SIGTERM, old_term);
        }
        return Err(err).context("forking child for 'recab enter'");
    }
    if pid == 0 {
        unsafe {
            libc::signal(libc::SIGINT, old_int);
            libc::signal(libc::SIGQUIT, old_quit);
            libc::signal(libc::SIGTERM, old_term);
            run_child(&plan);
        }
    }

    let mut status: libc::c_int = 0;
    loop {
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        if waited < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            unsafe {
                libc::signal(libc::SIGINT, old_int);
                libc::signal(libc::SIGQUIT, old_quit);
                libc::signal(libc::SIGTERM, old_term);
            }
            return Err(err).context("waiting for 'recab enter' child");
        }
        break;
    }
    unsafe {
        libc::signal(libc::SIGINT, old_int);
        libc::signal(libc::SIGQUIT, old_quit);
        libc::signal(libc::SIGTERM, old_term);
    }

    if !options.read_only {
        let wrote = before_mark.is_none_or(|m| !m.holds(&other_point));
        if wrote {
            crate::proven::note_write(&running);
        }
    }
    drop(_lock);

    let code = if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        1
    };
    Ok(code)
}
