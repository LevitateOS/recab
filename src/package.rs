//! What recab's package carries besides the binary, written by `recab
//! install-unit --init <init>` into the tree Recipe packages: the
//! `recab-started` service for the image's init system, enabled, a daily job
//! and the read-only root's runtime policy. The service runs `recab started`
//! once per boot, which makes the booted root the boot default once startup
//! finished. The daily job (a systemd timer, a script for OpenRC's crond) runs
//! `recab copy --if-due`.

use anyhow::{Context, Result};
use distro_profile::InitSystem;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use crate::error::refuse;

/// Where the package installs recab, unless the packager says otherwise.
pub const RECAB_BIN: &str = "/usr/bin/recab";

const STARTED_SERVICE: &str = include_str!("services/recab-started.service");
const STARTED_OPENRC: &str = include_str!("services/recab-started.openrc");
const COPY_DUE_SERVICE: &str = include_str!("services/recab-copy-due.service");
const COPY_DUE_TIMER: &str = include_str!("services/recab-copy-due.timer");
const COPY_DUE_PERIODIC: &str = include_str!("services/recab-copy-due.periodic");

/// What the services say they are.
const STARTED: &str = "Make the booted root the boot default once startup finished";
const COPY_DUE: &str = "Make the other root a copy of the booted root when that is due";
/// systemd starts the service with `sysinit.target`, OpenRC in its `boot`
/// runlevel: both early, alongside the rest of startup.
const SYSTEMD_WANTED_BY: &str = "sysinit.target";
const OPENRC_RUNLEVEL: &str = "boot";

/// A file of the package.
struct Packaged {
    /// Relative to the root.
    path: &'static str,
    template: &'static str,
    mode: u32,
    description: &'static str,
    /// The link that enables it, relative to the root.
    link: Option<String>,
}

fn files(init: InitSystem) -> Vec<Packaged> {
    let started = Packaged {
        path: match init {
            InitSystem::Systemd => "usr/lib/systemd/system/recab-started.service",
            InitSystem::Openrc => "etc/init.d/recab-started",
        },
        template: match init {
            InitSystem::Systemd => STARTED_SERVICE,
            InitSystem::Openrc => STARTED_OPENRC,
        },
        mode: match init {
            InitSystem::Systemd => 0o644,
            InitSystem::Openrc => 0o755,
        },
        description: STARTED,
        link: Some(started_service_link(init)),
    };
    let copy_due = |path, template, mode, link| Packaged {
        path,
        template,
        mode,
        description: COPY_DUE,
        link,
    };
    match init {
        InitSystem::Systemd => vec![
            started,
            copy_due(
                "usr/lib/systemd/system/recab-copy-due.service",
                COPY_DUE_SERVICE,
                0o644,
                None,
            ),
            copy_due(
                "usr/lib/systemd/system/recab-copy-due.timer",
                COPY_DUE_TIMER,
                0o644,
                Some("etc/systemd/system/timers.target.wants/recab-copy-due.timer".into()),
            ),
        ],
        // crond runs what is in this folder; there is nothing to enable.
        InitSystem::Openrc => vec![
            started,
            copy_due(
                "etc/periodic/daily/recab-copy-due",
                COPY_DUE_PERIODIC,
                0o755,
                None,
            ),
        ],
    }
}

/// The link that enables the `recab-started` service, relative to the root.
pub fn started_service_link(init: InitSystem) -> String {
    match init {
        InitSystem::Systemd => {
            format!("etc/systemd/system/{SYSTEMD_WANTED_BY}.wants/recab-started.service")
        }
        InitSystem::Openrc => format!("etc/runlevels/{OPENRC_RUNLEVEL}/recab-started"),
    }
}

/// `template` with its `@NAME@` placeholders filled; one left unfilled is
/// an error.
fn render(template: &str, values: &[(&str, &str)]) -> Result<String> {
    let mut text = template.to_string();
    for (name, value) in values {
        text = text.replace(&format!("@{name}@"), value);
    }
    let mut rest = text.as_str();
    while let Some(start) = rest.find('@') {
        let after = &rest[start + 1..];
        let name_len = after
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || *b == b'_')
            .count();
        if name_len > 0 && after[name_len..].starts_with('@') {
            return Err(refuse(format!(
                "the service template has an unfilled @{}@",
                &after[..name_len]
            )));
        }
        rest = after;
    }
    Ok(text)
}

/// Write the services for `init` (running the binary at `bin`), their
/// enabling links and the runtime policy into the package tree `root`.
pub(crate) fn write(root: &Path, init: InitSystem, bin: &str) -> Result<()> {
    let name = Path::new(bin)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("recab");
    for file in files(init) {
        let text = render(
            file.template,
            &[
                ("RECAB", bin),
                ("NAME", name),
                ("DESCRIPTION", file.description),
                ("WANTED_BY", SYSTEMD_WANTED_BY),
            ],
        )?;
        let path = root.join(file.path);
        target_root::write_durable(&path, text.as_bytes(), Some(file.mode))
            .with_context(|| format!("writing '{}'", path.display()))?;
        if let Some(link) = file.link {
            enable(root, file.path, &root.join(link))?;
        }
    }

    let policy = crate::runtime::Policy::check(root, init)?;
    for note in &policy.notes {
        eprintln!("recab: {note}");
    }
    policy.apply(root)
}

/// Make `link` point at the service `path`.
fn enable(root: &Path, path: &str, link: &Path) -> Result<()> {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating '{}'", parent.display()))?;
    }
    if target_root::exists(link)? {
        fs::remove_file(link).with_context(|| format!("replacing '{}'", link.display()))?;
    }
    symlink(Path::new("/").join(path), link)
        .with_context(|| format!("enabling '{path}' in '{}'", root.display()))
}
