use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use anyhow::{Context, Error, Result, anyhow, bail, ensure};
use clap::{Parser, Subcommand};
use fapt::commands;
use fapt::installed::InstalledState;
use fapt::sources_list;
use fapt::system::System;

#[derive(Parser)]
struct Cli {
    /// explicitly set the APT sources.list or .sources search path
    /// (repository verification uses --keyring or the bundled keys)
    #[clap(long, value_name = "PREFIX")]
    sources_list: Option<PathBuf>,
    /// explicitly add a keyring search path
    #[clap(long, value_name = "PREFIX", number_of_values = 1)]
    keyring: Option<Vec<PathBuf>>,
    /// explicitly set the cache directory
    #[clap(short = 'c', long, value_name = "DIRECTORY")]
    cache_dir: Option<PathBuf>,
    /// a sources.list entry, e.g. 'debs http://deb.debian.org/debian sid main contrib'
    #[clap(short = 'r', long, value_name = "LINE", num_args = 1)]
    sources_line: Option<Vec<String>>,
    /// an explicit arch (e.g. 'amd64'); the first provided will be the 'primary'
    arch: Option<Vec<String>>,
    /// dpkg database location
    #[clap(long, value_name = "PATH", default_value = "/var/lib/dpkg")]
    system_dpkg: PathBuf,
    #[command(subcommand)]
    subcommand: Sub,
}

#[derive(Subcommand)]
enum Sub {
    Update,
    SourceNinja,
    /// Explain an installed package using a local or saved system snapshot
    Why {
        package: String,
        /// dpkg status snapshot (defaults to --system-dpkg/status)
        #[arg(long, value_name = "FILE")]
        status: Option<PathBuf>,
        /// APT automatic-install flags from the same snapshot
        #[arg(
            long,
            value_name = "FILE",
            default_value = "/var/lib/apt/extended_states"
        )]
        extended_states: PathBuf,
        /// Optional saved output from dpkg --get-selections
        #[arg(long, value_name = "FILE")]
        selections: Option<PathBuf>,
        /// Native architecture of the snapshot, including for Architecture: all
        #[arg(long, default_value = "amd64")]
        native_architecture: String,
    },
}

fn main() -> Result<()> {
    let matches: Cli = Cli::parse();

    if let Sub::Why {
        package,
        status,
        extended_states,
        selections,
        native_architecture,
    } = &matches.subcommand
    {
        let status = status
            .clone()
            .unwrap_or_else(|| matches.system_dpkg.join("status"));
        let mut state = InstalledState::from_files(&status, extended_states, native_architecture)?;
        if let Some(path) = selections {
            state.apply_selections(io::BufReader::new(
                fs::File::open(path)
                    .with_context(|| format!("opening selections {}", path.display()))?,
            ))?;
        }
        print!("{}", state.dependency_graph().why(package)?);
        return Ok(());
    }

    let mut sources_entries = Vec::with_capacity(16);
    if let Some(prefix) = matches.sources_list {
        for prefix in expand_dot_d(prefix, Some("sources"))? {
            sources_entries.extend(
                sources_list::read_file(&prefix)
                    .with_context(|| anyhow!("loading sources.list: {:?}", prefix))?,
            );
        }
    }

    if let Some(lines) = matches.sources_line {
        for line in lines.iter() {
            let entries = sources_list::read(io::Cursor::new(line))
                .with_context(|| anyhow!("parsing command line: {:?}", line))?;

            ensure!(
                !entries.is_empty(),
                "{:?} resulted in no valid entries",
                line
            );

            sources_entries.extend(entries);
        }
    }

    let arches = match matches.arch {
        Some(arches) => arches.iter().cloned().collect(),
        None => vec!["amd64".to_string()],
    };

    if sources_entries.is_empty() {
        bail!(concat!(
            "No sources-list entries; either specify a non-empty",
            "--sources-list, or provide some --sources-lines"
        ));
    }

    let mut system = System::cache_only()?;
    system.add_sources_entries(sources_entries.clone().into_iter());
    if let Some(keyring_paths) = matches.keyring {
        for keyring_path in keyring_paths {
            for path in expand_dot_d(keyring_path, None)? {
                system.add_keys_from(
                    fs::File::open(&path)
                        .with_context(|| anyhow!("opening key file: {:?}", path))?,
                )?;
            }
        }
    } else {
        commands::add_builtin_keys(&mut system);
    }

    system.set_arches(&arches);

    system.set_dpkg_database(&matches.system_dpkg);

    match matches.subcommand {
        Sub::SourceNinja => {
            commands::source_ninja(&system)?;
        }
        Sub::Update => {
            system.update()?;
        }
        Sub::Why { .. } => unreachable!("handled before loading repository configuration"),
    }

    Ok(())
}

fn expand_dot_d<P: AsRef<Path>>(
    path: P,
    additional_extension: Option<&str>,
) -> Result<Vec<PathBuf>, Error> {
    let mut ret = Vec::new();

    let path = path.as_ref();

    if path.is_dir() {
        bail!("you must provide a file, not a directory");
    }

    if path.is_file() {
        ret.push(path.to_path_buf());
    }

    let extension = path.extension();

    let mut dot_d = path.as_os_str().to_owned();
    dot_d.push(".d");

    let dot_d: PathBuf = dot_d.into();

    if dot_d.is_dir() {
        for file in fs::read_dir(dot_d)? {
            let file = file?.path();
            if file.is_file()
                && (file.extension() == extension
                    || additional_extension
                        .is_some_and(|ext| file.extension() == Some(OsStr::new(ext))))
            {
                ret.push(file);
            }
        }
    }

    if ret.is_empty() {
        bail!("no .d matches for {:?}", path);
    }

    Ok(ret)
}

#[cfg(test)]
mod tests {
    use super::expand_dot_d;
    use std::fs;

    #[test]
    fn discover_classic_and_deb822_sources() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("sources.list");
        let fragments = dir.path().join("sources.list.d");
        fs::create_dir(&fragments).unwrap();
        let classic = fragments.join("classic.list");
        let deb822 = fragments.join("modern.sources");
        for path in [&main, &classic, &deb822, &fragments.join("ignored.txt")] {
            fs::write(path, "").unwrap();
        }
        let paths = expand_dot_d(&main, Some("sources")).unwrap();
        assert_eq!(3, paths.len());
        assert!(paths.contains(&main));
        assert!(paths.contains(&classic));
        assert!(paths.contains(&deb822));
        assert!(!expand_dot_d(&main, None).unwrap().contains(&deb822));
    }
}
