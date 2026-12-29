//! What recab reads of Recipe's receipt (`usr/lib/recipe/system.json`), the
//! list of the packages a root holds with every file they own. Recipe owns the
//! format (its `src/system.rs`). recab only reads it, but for [`without`], which
//! `copy` uses on the copy it is making.

use anyhow::{Context, Result};
use serde::de::{self, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use crate::error::refuse;
use crate::filesystem::Root;
use crate::inventory::Node;

/// The receipt, relative to a root.
pub(crate) const RECEIPT: &str = "usr/lib/recipe/system.json";
/// The receipt format recab reads.
const SCHEMA_VERSION: u32 = 2;
/// The package that stands for the release itself.
pub(crate) const RELEASE: &str = "base";
/// The caches Recipe makes again after every change.
pub(crate) const EFFECTS: &str = "system-effects";
/// Packages that only follow from the others; never named to a person.
pub(crate) const HIDDEN: &[&str] = &[EFFECTS, "previous-kernel"];
const SELINUX: &[u8] = b"security.selinux";

/// The recipes of the release's own packages, in every root.
const RELEASE_RECIPES: &str = "usr/lib/recipe/system-recipes";

/// The recipes of signed updates: as Recipe keeps them, and as recupdate did
/// before system release 1.4.
const SIGNED_UPDATES: &[&str] = &["recipe/signed", "recupdate/app-updates"];

/// Which version of a package a root holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Version {
    pub version: String,
    /// The digest of the recipe that made it.
    pub digest: String,
    /// Where that recipe was.
    #[serde(skip)]
    pub recipe: String,
}

/// The same package from the same recipe, wherever that lay.
impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version && self.digest == other.digest
    }
}

impl Version {
    /// Made from a recipe the release brought.
    pub fn of_release(&self) -> bool {
        // By the end of the folder: an update runs them in the other root,
        // under where that is mounted.
        Path::new(&self.recipe)
            .parent()
            .is_some_and(|folder| folder.ends_with(RELEASE_RECIPES))
    }

    /// Made from a signed update of the program between releases.
    pub fn of_signed_update(&self) -> bool {
        // In a folder per list, or per release.
        Path::new(&self.recipe)
            .ancestors()
            .nth(2)
            .is_some_and(|folder| SIGNED_UPDATES.iter().any(|kept| folder.ends_with(kept)))
    }
}

pub(crate) type Versions = BTreeMap<String, Version>;

#[derive(Deserialize)]
struct Raw<Files> {
    schema_version: u32,
    packages: BTreeMap<String, RawPackage<Files>>,
}

#[derive(Deserialize)]
struct RawPackage<Files> {
    version: String,
    recipe: String,
    recipe_digest: String,
    files: Files,
    #[serde(default)]
    accounts: Vec<Account>,
}

/// An account a package made, or a user it added to `group`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Account {
    pub name: String,
    #[serde(default)]
    pub group: Option<String>,
}

/// One file as the receipt records it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Recorded {
    /// `f`, `l`, `h` (a hard link) or `d`.
    kind: char,
    mode: u32,
    extra: Extra,
    link: Option<String>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Extra {
    uid: u32,
    gid: u32,
    user: Option<String>,
    group: Option<String>,
    /// Name to value in hex.
    xattrs: BTreeMap<String, String>,
    link: Option<String>,
    sha256: Option<String>,
}

impl Recorded {
    pub fn is_folder(&self) -> bool {
        self.kind == 'd'
    }

    /// The folder `node` with the mode, owner and attributes Recipe gave it.
    pub fn restored(&self, node: &Node) -> Node {
        let mut node = node.clone();
        node.mode = self.mode & 0o7777;
        if self.extra.user.is_none() {
            node.uid = self.extra.uid;
        }
        if self.extra.group.is_none() {
            node.gid = self.extra.gid;
        }
        node.xattrs.retain(|(name, _)| name == SELINUX);
        for (name, value) in &self.extra.xattrs {
            if name.as_bytes() != SELINUX {
                let value = (0..value.len() / 2)
                    .filter_map(|at| u8::from_str_radix(value.get(2 * at..2 * at + 2)?, 16).ok())
                    .collect();
                node.xattrs.push((name.as_bytes().to_vec(), value));
            }
        }
        node.xattrs.sort();
        node
    }

    /// Whether `node` is a file or link like this one, whatever it holds.
    pub fn matches_but_contents(&self, node: &Node) -> bool {
        let any = Self {
            link: node
                .link
                .as_deref()
                .map(|link| String::from_utf8_lossy(link).into_owned()),
            sha256: None,
            ..self.clone()
        };
        !self.is_folder() && any.matches(node)
    }

    /// Whether `node` is what Recipe wrote. An owner Recipe recorded by name
    /// is not compared: the name's number belongs to the root.
    pub fn matches(&self, node: &Node) -> bool {
        let kind = match self.kind {
            'd' => "dir",
            'l' => "link",
            _ => "file",
        };
        let xattrs: BTreeMap<String, String> = node
            .xattrs
            .iter()
            .filter(|(name, _)| name != SELINUX)
            .map(|(name, value)| {
                let hex = value.iter().map(|b| format!("{b:02x}")).collect();
                (String::from_utf8_lossy(name).into_owned(), hex)
            })
            .collect();
        let recorded: BTreeMap<String, String> = self
            .extra
            .xattrs
            .iter()
            .filter(|(name, _)| name.as_bytes() != SELINUX)
            .map(|(name, value)| (name.clone(), value.to_ascii_lowercase()))
            .collect();
        node.kind == kind
            && (self.kind == 'l' || node.mode == self.mode & 0o7777)
            && (self.extra.user.is_some() || node.uid == self.extra.uid)
            && (self.extra.group.is_some() || node.gid == self.extra.gid)
            && (self.kind != 'l' || self.link.as_deref().map(str::as_bytes) == node.link.as_deref())
            && (self.sha256.is_none() || self.sha256 == node.content)
            && xattrs == recorded
    }
}

/// A package's files, one array per path: `[shared, rest, kind, value...,
/// extra?]`. A path begins with the first `shared` bytes of the one before it.
struct Files(Vec<(String, Recorded)>);

impl<'de> Deserialize<'de> for Files {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct All;
        impl<'de> Visitor<'de> for All {
            type Value = Files;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("the files of a package")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Files, A::Error> {
                let mut files: Vec<(String, Recorded)> = Vec::new();
                while let Some(One(shared, rest, file)) = seq.next_element()? {
                    let start = files
                        .last()
                        .map_or("", |(path, _)| path.as_str())
                        .get(..shared)
                        .ok_or_else(|| de::Error::custom("a file record shares too much"))?;
                    files.push((format!("{start}{rest}"), file));
                }
                Ok(Files(files))
            }
        }
        deserializer.deserialize_seq(All)
    }
}

struct One(usize, String, Recorded);

impl<'de> Deserialize<'de> for One {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Record;
        impl<'de> Visitor<'de> for Record {
            type Value = One;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a file record")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<One, A::Error> {
                let short = || de::Error::custom("a file record is too short");
                let shared = seq.next_element()?.ok_or_else(short)?;
                let rest = seq.next_element()?.ok_or_else(short)?;
                let code: String = seq.next_element()?.ok_or_else(short)?;
                let unknown = || de::Error::custom(format!("unknown file kind '{code}'"));
                let (kind, usual) = match code.as_bytes().first() {
                    Some(b'f') => ('f', 0o644),
                    Some(b'h') => ('h', 0o644),
                    Some(b'l') => ('l', 0o777),
                    Some(b'd') => ('d', 0o755),
                    _ => return Err(unknown()),
                };
                let mode = match &code[1..] {
                    "" => usual,
                    digits => u32::from_str_radix(digits, 8).map_err(|_| unknown())?,
                };
                let (mut link, mut sha256) = (None, None);
                if matches!(kind, 'l' | 'h') {
                    link = seq.next_element::<Option<String>>()?.ok_or_else(short)?;
                }
                if matches!(kind, 'f' | 'h') {
                    sha256 = seq.next_element::<Option<String>>()?.ok_or_else(short)?;
                }
                let extra: Extra = seq.next_element()?.unwrap_or_default();
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                let file = Recorded {
                    kind,
                    mode,
                    link: link.or_else(|| extra.link.clone()),
                    sha256: sha256.or_else(|| extra.sha256.clone()),
                    extra,
                };
                Ok(One(shared, rest, file))
            }
        }
        deserializer.deserialize_seq(Record)
    }
}

/// The receipt of the root at `root`; `None` when it has none.
pub(crate) fn text(root: &Path) -> Result<Option<String>> {
    Root::open(root)?.optional_text(Path::new(RECEIPT))
}

fn parse<F: for<'de> Deserialize<'de>>(text: &str) -> Result<Raw<F>> {
    let raw: Raw<F> = serde_json::from_str(text)
        .with_context(|| format!("/{RECEIPT} is not a receipt recab can read"))?;
    if raw.schema_version != SCHEMA_VERSION {
        return Err(refuse(format!(
            "/{RECEIPT} has format {}, and this recab reads format {SCHEMA_VERSION}; start the root with the newer system and run the command there",
            raw.schema_version
        )));
    }
    Ok(raw)
}

/// The receipt `text` without the files `drop` names, by package: those
/// packages no longer say they own them.
pub(crate) fn without(text: &str, drop: &BTreeMap<&str, BTreeSet<&str>>) -> Result<String> {
    let unusable = || format!("/{RECEIPT} is not a receipt recab can read");
    parse::<IgnoredAny>(text)?;
    let mut receipt: serde_json::Value = serde_json::from_str(text).with_context(unusable)?;
    for (name, paths) in drop {
        let files = receipt["packages"]
            .get_mut(name)
            .and_then(|package| package["files"].as_array_mut());
        let Some(rows) = files else {
            continue;
        };
        // Each path is told by what it shares with the one before it, so the
        // one after a dropped path is told anew.
        let (mut before, mut kept) = (String::new(), String::new());
        let mut left = Vec::with_capacity(rows.len());
        for mut row in std::mem::take(rows) {
            let shared = row[0].as_u64().with_context(unusable)? as usize;
            let rest = row[1].as_str().with_context(unusable)?;
            let path = format!("{}{rest}", before.get(..shared).with_context(unusable)?);
            if !paths.contains(path.as_str()) {
                let shared: usize = path
                    .chars()
                    .zip(kept.chars())
                    .take_while(|(a, b)| a == b)
                    .map(|(a, _)| a.len_utf8())
                    .sum();
                row[0] = shared.into();
                row[1] = path[shared..].into();
                left.push(row);
                kept.clone_from(&path);
            }
            before = path;
        }
        *rows = left;
    }
    Ok(serde_json::to_string(&receipt)?)
}

/// The packages of the receipt `text`, without their files: quick.
pub(crate) fn versions(text: Option<&str>) -> Result<Versions> {
    let Some(text) = text else {
        return Ok(Versions::new());
    };
    Ok(parse::<IgnoredAny>(text)?
        .packages
        .into_iter()
        .map(|(name, p)| {
            let version = Version {
                version: p.version,
                digest: p.recipe_digest,
                recipe: p.recipe,
            };
            (name, version)
        })
        .collect())
}

/// A whole receipt, with who owns each path.
#[derive(Default)]
pub(crate) struct Receipt {
    pub versions: Versions,
    pub accounts: BTreeMap<String, Vec<Account>>,
    /// Path to its owners, each with the file as recorded.
    owners: HashMap<String, Vec<(String, Recorded)>>,
}

impl Receipt {
    pub fn read(text: Option<&str>) -> Result<Self> {
        let mut receipt = Self::default();
        let Some(text) = text else {
            return Ok(receipt);
        };
        for (name, package) in parse::<Files>(text)?.packages {
            for (path, file) in package.files.0 {
                receipt
                    .owners
                    .entry(path)
                    .or_default()
                    .push((name.clone(), file));
            }
            receipt.accounts.insert(name.clone(), package.accounts);
            receipt.versions.insert(
                name,
                Version {
                    version: package.version,
                    digest: package.recipe_digest,
                    recipe: package.recipe,
                },
            );
        }
        Ok(receipt)
    }

    /// The packages that own `path`.
    pub fn owners(&self, path: &[u8]) -> &[(String, Recorded)] {
        std::str::from_utf8(path)
            .ok()
            .and_then(|path| self.owners.get(path))
            .map_or(&[], Vec::as_slice)
    }

    /// The files package `name` owns.
    pub fn files<'a>(&'a self, name: &'a str) -> impl Iterator<Item = (&'a str, &'a Recorded)> {
        self.owners.iter().flat_map(move |(path, owners)| {
            owners
                .iter()
                .filter(move |(owner, _)| owner == name)
                .map(move |(_, file)| (path.as_str(), file))
        })
    }

    /// Only the packages `keep` names.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.versions.retain(|name, _| keep(name));
        self.accounts.retain(|name, _| keep(name));
        self.owners.retain(|_, owners| {
            owners.retain(|(name, _)| keep(name));
            !owners.is_empty()
        });
    }
}
