//! Read-only installed-system snapshots and dependency explanations.
//!
//! This models the installed versions, not candidate versions or hypothetical
//! transactions. It does not implement APT's policy, conflict solver, or history.
//! The complete dependency groups are kept separately from the chosen explanation
//! forest so future reachability/dominator analysis need not use a single trace.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::fs::File;
use std::io::{BufRead, Read};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use crate::parse::ConstraintOperator;
use crate::parse::state::{self, InstalledPackage, PackageId, RelationKind, Selection};

/// An immutable set of fully installed package versions and APT automatic flags.
#[derive(Debug)]
pub struct InstalledState {
    packages: Vec<InstalledPackage>,
    native_architecture: String,
}

impl InstalledState {
    /// Read status and extended states from streams, suitable for saved snapshots.
    /// An empty extended-states stream means all packages are manual.
    pub fn read(status: impl Read, extended_states: impl Read, native: &str) -> Result<Self> {
        ensure!(
            !native.is_empty() && native != "all" && native != "any",
            "a native architecture is required"
        );
        let mut packages = state::read_status(status, native).context("reading dpkg status")?;
        packages.sort_by(|a, b| a.id.cmp(&b.id));
        ensure!(
            packages.windows(2).all(|pair| pair[0].id != pair[1].id),
            "duplicate installed package identity"
        );
        let flags =
            state::read_extended_states(extended_states).context("reading APT extended states")?;
        let flags: BTreeMap<_, _> = flags
            .into_iter()
            .map(|flag| ((flag.package, flag.architecture), flag.automatic))
            .collect();
        for package in &mut packages {
            let flag = flags
                .get(&(
                    package.id.name.clone(),
                    Some(package.id.architecture.clone()),
                ))
                .or_else(|| {
                    flags.get(&(package.id.name.clone(), Some(package.architecture.clone())))
                })
                .or_else(|| flags.get(&(package.id.name.clone(), None)));
            package.automatic = flag.copied().unwrap_or(false);
        }
        Ok(Self {
            packages,
            native_architecture: native.to_string(),
        })
    }

    /// Open the two snapshot files. Unreadable or missing files are errors: a
    /// missing automatic-state file must not silently turn every package manual.
    pub fn from_files(status: &Path, extended_states: &Path, native: &str) -> Result<Self> {
        Self::read(
            File::open(status).with_context(|| format!("opening {}", status.display()))?,
            File::open(extended_states)
                .with_context(|| format!("opening {}", extended_states.display()))?,
            native,
        )
    }

    /// Override desired selections using saved `dpkg --get-selections` output.
    /// Unknown packages are ignored: this is an installed snapshot, not a plan
    /// to install versions for which no metadata was supplied. Unqualified names
    /// affect the native package only; foreign packages require `name:arch`.
    pub fn apply_selections(&mut self, reader: impl BufRead) -> Result<()> {
        for (query, selection) in state::read_selections(reader)? {
            let (name, arch) = query
                .split_once(':')
                .unwrap_or((&query, &self.native_architecture));
            for package in &mut self.packages {
                if package.id.name == name
                    && (package.id.architecture == arch
                        || (arch == "all" && package.architecture == "all"))
                {
                    package.selection = selection;
                }
            }
        }
        Ok(())
    }

    /// Packages in stable identity order. Indices are valid for this snapshot.
    pub fn packages(&self) -> &[InstalledPackage] {
        &self.packages
    }

    /// Resolve `name` (preferring native architecture) or `name:architecture`.
    pub fn find(&self, query: &str) -> Result<usize> {
        let (name, arch) = query
            .split_once(':')
            .map_or((query, None), |(name, arch)| (name, Some(arch)));
        let matches: Vec<_> = self
            .packages
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.id.name == name
                    && arch.is_none_or(|arch| {
                        arch == p.id.architecture || (arch == "all" && p.architecture == "all")
                    })
            })
            .map(|(index, _)| index)
            .collect();
        if matches.len() == 1 {
            return Ok(matches[0]);
        }
        if arch.is_none() {
            if let Some(index) = matches
                .iter()
                .find(|&&index| self.packages[index].id.architecture == self.native_architecture)
            {
                return Ok(*index);
            }
        }
        if matches.is_empty() {
            bail!("package {query:?} is not installed in this snapshot");
        }
        bail!("package {query:?} is ambiguous; specify name:architecture")
    }

    /// Resolve installed dependency groups without changing the snapshot.
    pub fn dependency_graph(&self) -> DependencyGraph<'_> {
        DependencyGraph::new(self)
    }
}

/// A positive dependency OR group and all installed, version/architecture-matching
/// solutions. Empty hard groups remain visible as unsatisfied dependencies.
/// Candidate indices refer to `InstalledState::packages()` and retain alternative
/// order, with real packages before virtual providers within each alternative.
#[derive(Clone, Debug)]
pub struct DependencyGroup {
    pub source: usize,
    pub relation: usize,
    pub candidates: Vec<usize>,
}

/// Installed solutions for every positive relationship in a snapshot.
pub struct DependencyGraph<'a> {
    state: &'a InstalledState,
    groups: Vec<DependencyGroup>,
    outgoing: Vec<Vec<usize>>,
}

impl<'a> DependencyGraph<'a> {
    fn new(state: &'a InstalledState) -> Self {
        let mut targets: HashMap<&str, Vec<(usize, Option<&str>)>> = HashMap::new();
        for (index, package) in state
            .packages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.selection.is_selected())
        {
            targets
                .entry(&package.id.name)
                .or_default()
                .push((index, Some(&package.version)));
        }
        for (index, package) in state
            .packages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.selection.is_selected())
        {
            for provided in package.provides.iter().flat_map(|dep| &dep.alternate) {
                let version = provided
                    .version_constraints
                    .first()
                    .filter(|constraint| constraint.operator == ConstraintOperator::Eq)
                    .map(|constraint| constraint.version.as_str());
                targets
                    .entry(&provided.package)
                    .or_default()
                    .push((index, version));
            }
        }
        let mut graph = Self {
            state,
            groups: Vec::new(),
            outgoing: vec![Vec::new(); state.packages.len()],
        };
        for (source, package) in state
            .packages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.selection.is_selected())
        {
            for (relation_index, relation) in package.relations.iter().enumerate() {
                let mut candidates = Vec::new();
                for (alternative, text) in relation
                    .dependency
                    .alternate
                    .iter()
                    .zip(relation.text.split('|'))
                {
                    // The generic Arch parser conflates all/any. Preserve the raw
                    // qualifier here, including :native, instead of using equality.
                    let name = text
                        .trim()
                        .split(|c: char| c.is_whitespace() || c == '(')
                        .next()
                        .unwrap_or("");
                    let qualifier = name.split_once(':').map(|(_, arch)| arch);
                    for &(target, version) in targets
                        .get(alternative.package.as_str())
                        .into_iter()
                        .flatten()
                    {
                        let target_package = &state.packages[target];
                        if architecture_matches(
                            package,
                            target_package,
                            qualifier,
                            &state.native_architecture,
                        ) && (alternative.version_constraints.is_empty()
                            || version.is_some_and(|version| {
                                alternative
                                    .version_constraints
                                    .iter()
                                    .all(|constraint| constraint.satisfied_by(version))
                            }))
                            && !candidates.contains(&target)
                        {
                            candidates.push(target);
                        }
                    }
                }
                graph.outgoing[source].push(graph.groups.len());
                graph.groups.push(DependencyGroup {
                    source,
                    relation: relation_index,
                    candidates,
                });
            }
        }
        graph
    }

    /// Full OR groups, independent of which reason was chosen for display.
    pub fn groups(&self) -> &[DependencyGroup] {
        &self.groups
    }

    /// Reconstruct one deterministic explanation. Seed held, essential, and
    /// protected packages, then consider manual packages in identity order,
    /// propagating hard dependencies after each root. Process Recommends before
    /// already satisfied Suggests, preferring newly discovered weak groups.
    /// Choose the first matching alternative
    /// only when a group has no selected solution. Record reasons at selection.
    ///
    /// This is an installed-only approximation, not APT solver3 compatibility.
    /// Unreached automatic packages are reported as retained automatic roots.
    pub fn why(&self, query: &str) -> Result<Explanation> {
        let target = self.state.find(query)?;
        ensure!(
            self.state.packages[target].selection.is_selected(),
            "{} is installed but selected for removal",
            self.state.packages[target].id
        );
        let mut reasons: Vec<Option<Reason>> = vec![None; self.state.packages.len()];
        let mut queues: [VecDeque<usize>; 4] = std::array::from_fn(|_| VecDeque::new());
        for (index, package) in self
            .state
            .packages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.selection.is_selected())
        {
            let root = if package.selection == Selection::Hold {
                Some(RootReason::Held)
            } else if package.essential {
                Some(RootReason::Essential)
            } else if package.protected {
                Some(RootReason::Protected)
            } else {
                None
            };
            if let Some(root) = root {
                reasons[index] = Some(Reason::Root(root));
                self.activate(index, &mut queues);
            }
        }
        self.propagate(&mut reasons, &mut queues, true);
        for (index, package) in self.state.packages.iter().enumerate() {
            if package.selection.is_selected() && !package.automatic && reasons[index].is_none() {
                reasons[index] = Some(Reason::Root(RootReason::Manual));
                self.activate(index, &mut queues);
                self.propagate(&mut reasons, &mut queues, true);
            }
        }
        self.propagate(&mut reasons, &mut queues, false);
        let mut current = target;
        let mut steps = Vec::new();
        let root_reason = loop {
            match reasons[current].as_ref() {
                Some(Reason::Dependency(group_index)) => {
                    let group = &self.groups[*group_index];
                    let package = &self.state.packages[group.source];
                    let relation = &package.relations[group.relation];
                    steps.push(ExplanationStep {
                        source: package.id.clone(),
                        target: self.state.packages[current].id.clone(),
                        kind: relation.kind,
                        dependency: relation.text.clone(),
                    });
                    current = group.source;
                }
                Some(Reason::Root(root)) => break *root,
                None => break RootReason::RetainedAutomatic,
            }
        };
        steps.reverse();
        Ok(Explanation {
            target: self.state.packages[target].id.clone(),
            root: self.state.packages[current].id.clone(),
            root_reason,
            steps,
        })
    }

    fn propagate(
        &self,
        reasons: &mut [Option<Reason>],
        queues: &mut [VecDeque<usize>; 4],
        hard_only: bool,
    ) {
        let count = if hard_only { 2 } else { 4 };
        while let Some(group_index) = queues[..count].iter_mut().find_map(VecDeque::pop_front) {
            let group = &self.groups[group_index];
            if group
                .candidates
                .iter()
                .any(|&candidate| reasons[candidate].is_some())
            {
                continue;
            }
            if let Some(&chosen) = group.candidates.first() {
                reasons[chosen] = Some(Reason::Dependency(group_index));
                self.activate(chosen, queues);
            }
        }
    }

    fn activate(&self, package: usize, queues: &mut [VecDeque<usize>; 4]) {
        for &index in &self.outgoing[package] {
            let group = &self.groups[index];
            let kind = self.state.packages[package].relations[group.relation].kind;
            if kind.is_hard() {
                queues[kind as usize].push_back(index);
            } else {
                queues[kind as usize].push_front(index);
            }
        }
    }
}

fn architecture_matches(
    source: &InstalledPackage,
    target: &InstalledPackage,
    qualifier: Option<&str>,
    native: &str,
) -> bool {
    match qualifier {
        Some("any") => target.multi_arch == "allowed",
        Some("native") => target.id.architecture == native,
        Some(arch) => target.id.architecture == arch || target.architecture == "all",
        None => {
            target.architecture == "all"
                || target.id.architecture == source.id.architecture
                || target.multi_arch == "foreign"
        }
    }
}

#[derive(Clone, Debug)]
enum Reason {
    Root(RootReason),
    Dependency(usize),
}

/// Why a chain terminates. Retained automatic roots do not imply manual install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootReason {
    Manual,
    Held,
    Essential,
    Protected,
    RetainedAutomatic,
}

#[derive(Clone, Debug)]
pub struct ExplanationStep {
    pub source: PackageId,
    pub target: PackageId,
    pub kind: RelationKind,
    /// Original OR group, including qualifiers and version constraints.
    pub dependency: String,
}

/// A chosen reason chain, separate from the full graph and installed sizes.
#[derive(Clone, Debug)]
pub struct Explanation {
    pub target: PackageId,
    pub root: PackageId,
    pub root_reason: RootReason,
    pub steps: Vec<ExplanationStep>,
}

impl fmt::Display for Explanation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} is selected for install because:", self.target)?;
        write!(f, "1. {} is selected for install", self.root)?;
        match self.root_reason {
            RootReason::Manual => {}
            RootReason::Held => write!(f, " (held)")?,
            RootReason::Essential => write!(f, " (essential)")?,
            RootReason::Protected => write!(f, " (protected)")?,
            RootReason::RetainedAutomatic => write!(
                f,
                " (retained automatic package; no dependency reason found)"
            )?,
        }
        writeln!(f)?;
        for (index, step) in self.steps.iter().enumerate() {
            write!(
                f,
                "{}. {} {} {}",
                index + 2,
                step.source,
                step.kind,
                step.dependency
            )?;
            let named_package = step.dependency.split([':', ' ', '(']).next();
            if step.dependency.contains('|') || named_package != Some(step.target.name.as_str()) {
                write!(f, " (selecting {})", step.target)?;
            }
            writeln!(f)?;
        }
        Ok(())
    }
}
