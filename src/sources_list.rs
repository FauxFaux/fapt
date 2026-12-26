//! Load repository entries from classic APT lists or Deb822 source files.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Error, anyhow, ensure};
use apt_sources::legacy::LegacyRepositories;
use apt_sources::{Repositories, Repository, RepositoryType};
use reqwest::Url;

/// One repository type, URI and suite to fetch, with its index restrictions.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Entry {
    pub src: bool,
    pub url: Url,
    pub suite_codename: String,
    pub components: Vec<String>,
    pub architectures: Option<Vec<String>>,
}

fn entries(repository: &Repository) -> Result<Vec<Entry>, Error> {
    if repository.enabled == Some(false) {
        return Ok(Vec::new());
    }
    // The fetching code expects dists/<suite>/<component>/... repositories.
    let components = repository
        .components
        .as_ref()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| anyhow!("flat repositories are unsupported"))?;
    ensure!(
        !repository.types.is_empty()
            && !repository.uris.is_empty()
            && !repository.suites.is_empty(),
        "repository must specify types, URIs and suites"
    );
    let mut entries = Vec::new();
    for original_uri in &repository.uris {
        let mut uri = original_uri.clone();
        if !uri.path().ends_with('/') {
            uri.path_segments_mut()
                .map_err(|_| anyhow!("unsupported repository URI: {original_uri}"))?
                .push("");
        }
        for suite in &repository.suites {
            ensure!(
                !suite.ends_with('/'),
                "flat repositories are unsupported: {suite}"
            );
            for (typ, src) in [
                (RepositoryType::Binary, false),
                (RepositoryType::Source, true),
            ] {
                if repository.types.contains(&typ) {
                    entries.push(Entry {
                        src,
                        url: uri.clone(),
                        suite_codename: suite.clone(),
                        components: components.clone(),
                        architectures: repository.architectures.clone(),
                    });
                }
            }
        }
    }
    Ok(entries)
}

fn read_single_line(line: &str) -> Result<Vec<Entry>, Error> {
    let line = line.split('#').next().unwrap_or_default().trim();
    if line.is_empty() {
        return Ok(Vec::new());
    }
    // fapt's shorthand for requesting both binary and source indexes.
    let both = line.split_whitespace().next() == Some("debs");
    let normalized;
    let line = if both {
        normalized = format!("deb{}", &line[4..]);
        normalized.as_str()
    } else {
        line
    };
    let parsed: LegacyRepositories = line.parse()?;
    // The upstream parser searches for matching lines and skips invalid ones.
    ensure!(parsed.len() == 1, "invalid sources.list entry: {line:?}");
    let mut repository = Repository::from(&parsed[0]);
    if both {
        repository.types.insert(RepositoryType::Source);
    }
    entries(&repository)
}

/// Read classic sources.list lines.
pub fn read<R: BufRead>(from: R) -> Result<Vec<Entry>, Error> {
    let mut entries = Vec::new();
    for (index, line) in from.lines().enumerate() {
        let context = || format!("reading sources.list line {}", index + 1);
        entries.extend(read_single_line(&line.with_context(context)?).with_context(context)?);
    }
    Ok(entries)
}

/// Read Deb822 source stanzas, skipping disabled repositories.
pub fn read_deb822(mut from: impl BufRead) -> Result<Vec<Entry>, Error> {
    let mut content = String::new();
    from.read_to_string(&mut content)?;
    let parsed: Repositories = content
        .parse()
        .map_err(|err| anyhow!("invalid Deb822 sources: {err}"))?;
    let mut result = Vec::new();
    for repository in parsed.iter() {
        result.extend(entries(repository)?);
    }
    Ok(result)
}

/// Read a source file, choosing Deb822 for files ending in `.sources`.
/// Repository signatures are verified with the system's configured keyring;
/// per-source Signed-By restrictions are not applied.
pub fn read_file(path: &Path) -> Result<Vec<Entry>, Error> {
    let from = BufReader::new(File::open(path)?);
    if path.extension().is_some_and(|ext| ext == "sources") {
        read_deb822(from)
    } else {
        read(from)
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, read, read_deb822};
    use std::io::Cursor;

    #[test]
    fn simple() {
        assert_eq!(
            vec![
                Entry {
                    src: false,
                    architectures: None,
                    url: "http://foo/".parse().unwrap(),
                    suite_codename: "bar".to_string(),
                    components: vec!["baz".to_string(), "quux".to_string()],
                },
                Entry {
                    src: true,
                    architectures: None,
                    url: "http://foo/".parse().unwrap(),
                    suite_codename: "bar".to_string(),
                    components: vec!["baz".to_string(), "quux".to_string()],
                }
            ],
            read(Cursor::new(
                "\ndeb http://foo bar baz quux\ndeb-src http://foo bar baz quux\n"
            ))
            .unwrap()
        );
    }

    #[test]
    fn legacy_options_and_shorthand() {
        let entries = read(Cursor::new("# disabled\n  debs [arch=amd64,arm64 signed-by=/keys/debian.gpg] https://example.org/debian stable main # comment")).unwrap();
        assert_eq!(2, entries.len());
        assert!(!entries[0].src);
        assert!(entries[1].src);
        assert_eq!("https://example.org/debian/", entries[0].url.as_str());
        assert_eq!(
            Some(vec!["amd64".into(), "arm64".into()]),
            entries[0].architectures
        );
        assert!(read(Cursor::new("deb http://foo bar baz\ninvalid entry")).is_err());
    }

    #[test]
    fn deb822_repositories() {
        let entries = read_deb822(Cursor::new("Types: deb deb-src\nURIs: https://example.org/debian https://mirror.example.org/debian/\nSuites: stable testing\nComponents: main contrib\nArchitectures: amd64 arm64\n\nTypes: deb\nURIs: https://disabled.example.org/\nSuites: stable\nComponents: main\nEnabled: no\n")).unwrap();
        assert_eq!(8, entries.len());
        assert_eq!("https://example.org/debian/", entries[0].url.as_str());
        assert_eq!("testing", entries[2].suite_codename);
        assert_eq!(
            "https://mirror.example.org/debian/",
            entries[4].url.as_str()
        );
        assert_eq!(vec!["main", "contrib"], entries[0].components);
        assert_eq!(
            Some(vec!["amd64".into(), "arm64".into()]),
            entries[0].architectures
        );
        assert!(
            entries
                .iter()
                .all(|entry| !entry.url.as_str().contains("disabled"))
        );
    }
}
