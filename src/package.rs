//! What recab's package carries besides the binary, written by `recab
//! install-unit --init <init>` into the tree Recipe packages: the
//! `recab-started` service for the image's init system, enabled, and the
//! read-only root's runtime policy. The service runs `recab started`
//! once per boot, which makes the booted root the boot default once startup
//! finished.
//!
//! No release carries these files: a system without A/B must not have them.
//! The installer writes them, and after that every copy and update writes them
//! into the other root ([`crate::runtime::apply_to_other`]), so a later recab
//! brings its own. That makes a difference between the roots which is nobody's
//! change ([`is_recabs`]).

use anyhow::{Context, Result};
use distro_profile::InitSystem;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use crate::error::refuse;
use crate::filesystem::Root;
use crate::inventory::Node;

/// Where the package installs recab, unless the packager says otherwise.
pub const RECAB_BIN: &str = "/usr/bin/recab";

const STARTED_SERVICE: &str = include_str!("services/recab-started.service");
const STARTED_OPENRC: &str = include_str!("services/recab-started.openrc");

/// What the service says it is.
const STARTED: &str = "Make the booted root the boot default once startup finished";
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
    /// The link that enables it, relative to the root.
    link: String,
}

fn started(init: InitSystem) -> Packaged {
    Packaged {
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
        link: started_service_link(init),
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

/// The service for `init` with its text, for the binary at `bin`.
fn rendered(init: InitSystem, bin: &str) -> Result<(Packaged, String)> {
    let name = Path::new(bin)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("recab");
    let file = started(init);
    let values = [
        ("RECAB", bin),
        ("NAME", name),
        ("DESCRIPTION", STARTED),
        ("WANTED_BY", SYSTEMD_WANTED_BY),
    ];
    let text = render(file.template, &values)?;
    Ok((file, text))
}

/// Write the service for `init` (running the binary at `bin`), its
/// enabling link and the runtime policy into the package tree `root`.
pub(crate) fn write(root: &Path, init: InitSystem, bin: &str) -> Result<()> {
    place(root, init, bin)?;
    let policy = crate::runtime::Policy::check(root, init)?;
    for note in &policy.notes {
        eprintln!("recab: {note}");
    }
    policy.apply(root)
}

/// The service and its enabling link alone. What is there already as it
/// should be is left untouched.
pub(crate) fn place(root: &Path, init: InitSystem, bin: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let opened = Root::open(root)?;
    let (file, text) = rendered(init, bin)?;
    let entry = opened.entry(Path::new(file.path), true)?;
    let there = match entry.file_type()? {
        Some(libc::S_IFREG) => {
            opened.optional_text(Path::new(file.path))?.as_deref() == Some(&text)
                && entry
                    .metadata()?
                    .is_some_and(|meta| meta.permissions().mode() & 0o7777 == file.mode)
        }
        _ => false,
    };
    if !there {
        clear(&entry)?;
        entry
            .write(text.as_bytes(), file.mode)
            .with_context(|| format!("writing '/{}'", file.path))?;
    }
    let entry = opened.entry(Path::new(&file.link), true)?;
    let target = Path::new("/").join(file.path);
    let there = entry.file_type()? == Some(libc::S_IFLNK) && entry.read_link()? == target;
    if !there {
        clear(&entry)?;
        entry
            .symlink(&target)
            .with_context(|| format!("enabling '{}' by '/{}'", file.path, file.link))?;
    }
    Ok(())
}

/// Remove the file or link at `entry`, if there is one.
fn clear(entry: &crate::filesystem::Entry) -> Result<()> {
    match entry.file_type()? {
        Some(_) => entry.remove_file(),
        None => Ok(()),
    }
}

/// What recab writes at each of its paths, on either init system.
fn recabs() -> &'static HashMap<Vec<u8>, Written> {
    static RECABS: OnceLock<HashMap<Vec<u8>, Written>> = OnceLock::new();
    RECABS.get_or_init(|| {
        let mut all = HashMap::new();
        for init in [InitSystem::Systemd, InitSystem::Openrc] {
            let (file, text) = rendered(init, RECAB_BIN).expect("the template has no other names");
            let target = format!("/{}", file.path).into_bytes();
            all.insert(file.link.into_bytes(), Written::Link(target));
            let digest = crate::inventory::digest(text.as_bytes());
            all.insert(file.path.into(), Written::File(digest, file.mode));
        }
        all
    })
}

enum Written {
    /// The digest of its text, and its mode.
    File(String, u32),
    Link(Vec<u8>),
}

/// recab writes a service file or its link at `path`.
pub(crate) fn is_recabs_path(path: &[u8]) -> bool {
    recabs().contains_key(path)
}

/// `node` is a service file or link as this recab writes it.
pub(crate) fn is_recabs(node: &Node) -> bool {
    match recabs().get(&node.path) {
        Some(Written::File(digest, mode)) => {
            node.kind == "file" && node.content.as_ref() == Some(digest) && node.mode == *mode
        }
        Some(Written::Link(target)) => node.link.as_ref() == Some(target),
        None => false,
    }
}
