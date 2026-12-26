//! Metadata from dpkg's `status` and APT's `extended_states` files.
//!
//! Unlike repository packages, status records may describe removed packages and
//! need not contain fields such as a maintainer or description.

use std::fmt;
use std::io::{BufRead, Read};
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail, ensure};

use debian_control::lossy::{Relation as PackageRelation, Relations};
use debversion::Version;

use crate::parse::deps;
use crate::rfc822::{self, RfcMapExt};

/// An APT package identity. Architecture-independent packages use the snapshot's
/// native architecture here; their original `Architecture: all` is preserved.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackageId {
    pub name: String,
    pub architecture: String,
}

impl fmt::Display for PackageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.name, self.architecture)
    }
}

/// Desired dpkg selection, distinct from installation and automatic state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Install,
    Hold,
    Deinstall,
    Purge,
}

impl FromStr for Selection {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "install" => Self::Install,
            "hold" => Self::Hold,
            "deinstall" => Self::Deinstall,
            "purge" => Self::Purge,
            _ => bail!("invalid dpkg selection: {value:?}"),
        })
    }
}

impl Selection {
    pub fn is_selected(self) -> bool {
        matches!(self, Self::Install | Self::Hold)
    }
}

/// Positive relationships considered by installed-state explanations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RelationKind {
    PreDepends,
    Depends,
    Recommends,
    Suggests,
}

impl RelationKind {
    pub fn is_hard(self) -> bool {
        matches!(self, Self::PreDepends | Self::Depends)
    }
}

impl fmt::Display for RelationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PreDepends => "Pre-Depends",
            Self::Depends => "Depends",
            Self::Recommends => "Recommends",
            Self::Suggests => "Suggests",
        })
    }
}

/// A complete OR group, retaining its original dependency text for display.
#[derive(Clone, Debug)]
pub struct Relation {
    pub kind: RelationKind,
    pub dependency: Vec<PackageRelation>,
    pub text: String,
}

/// One fully installed package, including its current version and size estimate.
#[derive(Clone, Debug)]
pub struct InstalledPackage {
    pub id: PackageId,
    pub architecture: String,
    pub version: Version,
    /// `Installed-Size` in KiB (1024 bytes), or `None` when absent.
    pub installed_size_kib: Option<u64>,
    pub selection: Selection,
    pub automatic: bool,
    pub essential: bool,
    pub protected: bool,
    /// Raw `Multi-Arch` value, defaulting to `no`.
    pub multi_arch: String,
    pub relations: Vec<Relation>,
    pub provides: Relations,
}

impl InstalledPackage {
    /// Size estimate in bytes; absence and overflow are errors, never zero.
    pub fn installed_size_bytes(&self) -> Result<u64> {
        self.installed_size_kib
            .ok_or_else(|| anyhow!("Installed-Size missing for {}", self.id))?
            .checked_mul(1024)
            .ok_or_else(|| anyhow!("Installed-Size overflows bytes for {}", self.id))
    }
}

/// Read fully installed records, skipping residual config and incomplete installs
/// before requiring package metadata. Missing automatic flags default to manual.
pub fn read_status(reader: impl Read, native_architecture: &str) -> Result<Vec<InstalledPackage>> {
    let mut packages = Vec::new();
    for (index, block) in rfc822::Blocks::new(reader, "status".into()).enumerate() {
        let block = block.with_context(|| format!("reading status record {}", index + 1))?;
        if block.trim().is_empty() {
            continue;
        }
        let map = rfc822::fields_in_block(block.trim_end()).collect_to_map()?;
        let status = map.get_value("Status").one_line_req()?;
        let fields: Vec<_> = status.split_whitespace().collect();
        ensure!(fields.len() == 3, "invalid Status: {status:?}");
        if fields[2] != "installed" {
            continue;
        }
        let selection = fields[0].parse()?;
        let name = map.get_value("Package").one_line_req()?;
        packages.push(
            parse_installed(&map, native_architecture, selection)
                .with_context(|| format!("parsing installed package {name}"))?,
        );
    }
    Ok(packages)
}

fn parse_installed(
    map: &rfc822::Map<'_>,
    native: &str,
    selection: Selection,
) -> Result<InstalledPackage> {
    let architecture = map.get_value("Architecture").one_line_req()?.to_string();
    let mut relations = Vec::new();
    for kind in [
        RelationKind::PreDepends,
        RelationKind::Depends,
        RelationKind::Recommends,
        RelationKind::Suggests,
    ] {
        if let Some(text) = map.get_value(&kind.to_string()).joined_lines() {
            let dependencies = deps::read(&text).with_context(|| format!("parsing {kind}"))?;
            for (dependency, text) in dependencies.0.into_iter().zip(text.split(',')) {
                ensure!(
                    dependency
                        .iter()
                        .all(|alt| alt.architectures.is_none() && alt.profiles.is_empty()),
                    "build restrictions are unsupported in installed dependencies: {text}"
                );
                relations.push(Relation {
                    kind,
                    dependency,
                    text: text.trim().to_string(),
                });
            }
        }
    }
    Ok(InstalledPackage {
        id: PackageId {
            name: map.get_value("Package").one_line_req()?.to_string(),
            architecture: if architecture == "all" {
                native.to_string()
            } else {
                architecture.clone()
            },
        },
        architecture,
        version: map.get_value("Version").one_line_req()?.parse()?,
        installed_size_kib: map
            .get_value("Installed-Size")
            .one_line()?
            .map(str::parse)
            .transpose()?,
        selection,
        automatic: false,
        essential: yes_no(map, "Essential")?,
        protected: yes_no(map, "Protected")?,
        multi_arch: map
            .get_value("Multi-Arch")
            .one_line()?
            .unwrap_or("no")
            .to_string(),
        relations,
        provides: deps::parse_dep(map.get("Provides").map(Vec::as_slice).unwrap_or(&[]))?,
    })
}

fn yes_no(map: &rfc822::Map<'_>, field: &str) -> Result<bool> {
    match map.get_value(field).one_line()? {
        None | Some("no") => Ok(false),
        Some("yes") => Ok(true),
        Some(other) => bail!("invalid {field}: {other:?}"),
    }
}

/// One APT automatic-install flag. Missing architecture applies to every matching
/// package; architecture-specific flags take precedence in `InstalledState`.
#[derive(Clone, Debug)]
pub struct AutomaticFlag {
    pub package: String,
    pub architecture: Option<String>,
    pub automatic: bool,
}

/// Read APT automatic flags, preserving optional architecture qualifiers.
pub fn read_extended_states(reader: impl Read) -> Result<Vec<AutomaticFlag>> {
    let mut flags = Vec::new();
    for block in rfc822::Blocks::new(reader, "extended_states".into()) {
        let block = block?;
        if block.trim().is_empty() {
            continue;
        }
        let map = rfc822::fields_in_block(block.trim_end()).collect_to_map()?;
        let automatic = match map.get_value("Auto-Installed").one_line()? {
            None | Some("0") => false,
            Some("1") => true,
            Some(value) => bail!("invalid Auto-Installed: {value:?}"),
        };
        flags.push(AutomaticFlag {
            package: map.get_value("Package").one_line_req()?.to_string(),
            architecture: map.get_value("Architecture").one_line_owned()?,
            automatic,
        });
    }
    Ok(flags)
}

/// Read optional `dpkg --get-selections` output. This supplies desired selection
/// state only; it cannot replace status metadata or automatic-install flags.
pub fn read_selections(reader: impl BufRead) -> Result<Vec<(String, Selection)>> {
    let mut selections = Vec::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line?;
        let words: Vec<_> = line.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        ensure!(
            words.len() == 2,
            "invalid selections line {}: {line:?}",
            index + 1
        );
        selections.push((
            words[0].to_string(),
            words[1]
                .parse()
                .with_context(|| format!("selections line {}", index + 1))?,
        ));
    }
    Ok(selections)
}
