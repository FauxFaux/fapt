use std::io::Cursor;

use fapt::installed::{InstalledState, RootReason};
use fapt::parse::state::{RelationKind, Selection};

const STATUS: &str = include_str!("state/desktop.status");
const AUTO: &str = include_str!("state/desktop.extended_states");
const EXPECTED: &str = "yaru-theme-gtk:amd64 is selected for install because:\n\
1. ubuntu-desktop:amd64 is selected for install\n\
2. ubuntu-desktop:amd64 Depends ubuntu-desktop-minimal\n\
3. ubuntu-desktop-minimal:amd64 Recommends yaru-theme-gtk\n";

fn package(name: &str, arch: &str, extra: &str) -> String {
    format!(
        "Package: {name}\nStatus: install ok installed\nArchitecture: {arch}\nVersion: 2:1.0-1\n{extra}\n\n"
    )
}

fn automatic(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("Package: {name}\nAuto-Installed: 1\n\n"))
        .collect()
}

#[test]
fn desktop_reason_chain_and_installed_sizes() {
    let mut state = InstalledState::read(STATUS.as_bytes(), AUTO.as_bytes(), "amd64").unwrap();
    state
        .apply_selections(Cursor::new(include_str!("state/desktop.selections")))
        .unwrap();
    assert_eq!(3, state.packages().len());
    let graph = state.dependency_graph();
    assert_eq!(EXPECTED, graph.why("yaru-theme-gtk").unwrap().to_string());
    assert_eq!(
        EXPECTED,
        graph.why("yaru-theme-gtk:amd64").unwrap().to_string()
    );
    assert_eq!(
        EXPECTED,
        graph.why("yaru-theme-gtk:all").unwrap().to_string()
    );
    let theme = &state.packages()[state.find("yaru-theme-gtk").unwrap()];
    assert_eq!("all", theme.architecture);
    assert_eq!(30627 * 1024, theme.installed_size_bytes().unwrap());
    assert!(
        state.packages()[state.find("ubuntu-desktop").unwrap()]
            .installed_size_kib
            .is_some()
    );
    assert!(
        graph.groups().iter().any(|group| {
            let package = &state.packages()[group.source];
            package.id.name == "ubuntu-desktop"
                && package.relations[group.relation].kind == RelationKind::Recommends
        }),
        "the unchosen direct recommendation must remain in the graph"
    );
    assert!(graph.why("removed").is_err());
}

#[test]
fn manual_packages_can_also_have_dependency_reasons() {
    let state = InstalledState::read(
        STATUS.as_bytes(),
        automatic(&["yaru-theme-gtk"]).as_bytes(),
        "amd64",
    )
    .unwrap();
    assert_eq!(
        EXPECTED,
        state
            .dependency_graph()
            .why("yaru-theme-gtk")
            .unwrap()
            .to_string()
    );
}

#[test]
fn cycles_terminate_and_orphans_are_not_labelled_manual() {
    let status = package("root", "amd64", "Depends: level-one")
        + &package("level-one", "amd64", "Depends: level-two")
        + &package("level-two", "amd64", "Depends: level-two, level-one")
        + &package("orphan", "amd64", "Depends: orphan");
    let state = InstalledState::read(
        status.as_bytes(),
        automatic(&["level-one", "level-two", "orphan"]).as_bytes(),
        "amd64",
    )
    .unwrap();
    let graph = state.dependency_graph();
    let explanation = graph.why("level-two").unwrap();
    assert_eq!("root", explanation.root.name);
    assert_eq!(2, explanation.steps.len());
    assert_eq!(
        RootReason::RetainedAutomatic,
        graph.why("orphan").unwrap().root_reason
    );
    assert_eq!(RootReason::Manual, graph.why("root").unwrap().root_reason);
    assert!(graph.why("absent").is_err());
}

#[test]
fn versioned_alternatives_and_virtual_providers() {
    let status = package(
        "root",
        "amd64",
        "Depends: old (>= 3:9) | api (>= 3), unversioned (>= 1), missing\nSuggests: suggested\nReplaces: ignored\nEnhances: ignored",
    ) + &package("old", "amd64", "")
        + &package("provider", "amd64", "Provides: api (= 4)")
        + &package("other-provider", "amd64", "Provides: api (= 5)")
        + &package("unversioned-provider", "amd64", "Provides: unversioned")
        + &package("suggested", "amd64", "")
        + &package("ignored", "amd64", "");
    let state = InstalledState::read(
        status.as_bytes(),
        automatic(&[
            "old",
            "provider",
            "other-provider",
            "unversioned-provider",
            "suggested",
            "ignored",
        ])
        .as_bytes(),
        "amd64",
    )
    .unwrap();
    let graph = state.dependency_graph();
    let group = &graph.groups()[0];
    assert_eq!(
        vec!["other-provider", "provider"],
        group
            .candidates
            .iter()
            .map(|&i| state.packages()[i].id.name.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        graph.groups()[1].candidates.is_empty(),
        "unversioned Provides cannot satisfy a versioned dependency"
    );
    assert!(graph.groups()[2].candidates.is_empty());
    let explanation = graph.why("other-provider").unwrap();
    assert_eq!("old (>= 3:9) | api (>= 3)", explanation.steps[0].dependency);
    assert!(
        explanation
            .to_string()
            .contains("(selecting other-provider:amd64)")
    );
    assert_eq!(
        RelationKind::Suggests,
        graph.why("suggested").unwrap().steps[0].kind
    );
    assert_eq!(
        RootReason::RetainedAutomatic,
        graph.why("ignored").unwrap().root_reason
    );
}

#[test]
fn already_selected_alternative_does_not_select_another_provider() {
    let status = package("zroot", "amd64", "Depends: first | second")
        + &package("first", "amd64", "")
        + &package("second", "amd64", "");
    let state =
        InstalledState::read(status.as_bytes(), automatic(&["first"]).as_bytes(), "amd64").unwrap();
    // second is a manual root. It already satisfies this OR group.
    let graph = state.dependency_graph();
    assert_eq!(
        RootReason::RetainedAutomatic,
        graph.why("first").unwrap().root_reason
    );
    assert_eq!(2, graph.groups()[0].candidates.len());
}

#[test]
fn architecture_qualifiers_and_foreign_packages() {
    let status = package(
        "root",
        "amd64",
        "Depends: lib:arm64, tool:any, native:native, cross, wrong\nPre-Depends: early",
    ) + &package("lib", "amd64", "Multi-Arch: same")
        + &package("lib", "arm64", "Multi-Arch: same")
        + &package("tool", "arm64", "Multi-Arch: allowed")
        + &package("native", "amd64", "")
        + &package("native", "arm64", "")
        + &package("cross", "arm64", "Multi-Arch: foreign")
        + &package("wrong", "arm64", "")
        + &package("early", "all", "");
    let state = InstalledState::read(
        status.as_bytes(),
        automatic(&["lib", "tool", "native", "cross", "wrong", "early"]).as_bytes(),
        "amd64",
    )
    .unwrap();
    let graph = state.dependency_graph();
    for query in ["lib:arm64", "tool:arm64", "native:amd64", "cross:arm64"] {
        assert_eq!("root", graph.why(query).unwrap().root.name, "{query}");
    }
    for query in ["lib:amd64", "native:arm64", "wrong:arm64"] {
        assert_eq!(
            RootReason::RetainedAutomatic,
            graph.why(query).unwrap().root_reason,
            "{query}"
        );
    }
    assert_eq!(
        RelationKind::PreDepends,
        graph.why("early").unwrap().steps[0].kind
    );
    assert_eq!(
        "amd64",
        state.packages()[state.find("lib").unwrap()].id.architecture
    );
}

#[test]
fn holds_automatic_flags_and_selection_overrides_are_distinct() {
    let status = package("held", "amd64", "")
        + &package("held", "arm64", "")
        + &package("essential", "amd64", "Essential: yes")
        + &package("protected", "amd64", "Protected: yes");
    let flags = automatic(&["held", "essential", "protected"])
        + "Package: held\nArchitecture: arm64\nAuto-Installed: 0\n\n";
    let mut state = InstalledState::read(status.as_bytes(), flags.as_bytes(), "amd64").unwrap();
    state
        .apply_selections(Cursor::new(
            "held hold\nheld:arm64 deinstall\nnot-installed install\n",
        ))
        .unwrap();
    let graph = state.dependency_graph();
    assert_eq!(RootReason::Held, graph.why("held").unwrap().root_reason);
    assert_eq!(
        RootReason::Essential,
        graph.why("essential").unwrap().root_reason
    );
    assert_eq!(
        RootReason::Protected,
        graph.why("protected").unwrap().root_reason
    );
    assert!(graph.why("held:arm64").is_err());
    let foreign = &state.packages()[state.find("held:arm64").unwrap()];
    assert!(!foreign.automatic);
    assert_eq!(Selection::Deinstall, foreign.selection);
    assert!(state.apply_selections(Cursor::new("held maybe\n")).is_err());
    assert!(
        state
            .apply_selections(Cursor::new("held install extra\n"))
            .is_err()
    );
}

#[test]
fn snapshot_record_boundaries_missing_sizes_and_invalid_metadata() {
    let status = format!(
        "\n\n{}",
        package("root", "all", "Depends:\n\tchild").to_string()
            + &package("child", "amd64", "Installed-Size: 0")
    );
    let status = status.replace('\n', "\r\n");
    let state =
        InstalledState::read(status.as_bytes(), automatic(&["child"]).as_bytes(), "amd64").unwrap();
    assert_eq!(
        1,
        state.dependency_graph().why("child").unwrap().steps.len()
    );
    assert!(
        state.packages()[state.find("root").unwrap()]
            .installed_size_bytes()
            .is_err()
    );
    assert_eq!(
        0,
        state.packages()[state.find("child").unwrap()]
            .installed_size_bytes()
            .unwrap()
    );
    assert!(
        InstalledState::read(
            package("bad", "amd64", "Installed-Size: -1").as_bytes(),
            &b""[..],
            "amd64"
        )
        .is_err()
    );
    assert!(
        InstalledState::read(
            package("bad", "amd64", "Depends: nonsense (").as_bytes(),
            &b""[..],
            "amd64"
        )
        .is_err()
    );
    assert!(
        InstalledState::read(
            STATUS.as_bytes(),
            &b"Package: bad\nAuto-Installed: 2\n"[..],
            "amd64"
        )
        .is_err()
    );
    assert!(
        InstalledState::read(
            (package("dup", "amd64", "") + &package("dup", "amd64", "")).as_bytes(),
            &b""[..],
            "amd64"
        )
        .is_err()
    );
}

#[test]
fn installed_size_conversion_rejects_overflow() {
    let status = package("large", "amd64", &format!("Installed-Size: {}", u64::MAX));
    let state = InstalledState::read(status.as_bytes(), &b""[..], "amd64").unwrap();
    assert_eq!(Some(u64::MAX), state.packages()[0].installed_size_kib);
    assert!(state.packages()[0].installed_size_bytes().is_err());
}

#[cfg(feature = "binaries")]
#[test]
fn why_cli_works_without_repository_configuration() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_fapt"))
        .args([
            "why",
            "yaru-theme-gtk",
            "--status",
            "tests/state/desktop.status",
            "--extended-states",
            "tests/state/desktop.extended_states",
            "--selections",
            "tests/state/desktop.selections",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(EXPECTED, String::from_utf8(output.stdout).unwrap());
    let failed = std::process::Command::new(env!("CARGO_BIN_EXE_fapt"))
        .args([
            "why",
            "missing",
            "--status",
            "tests/state/desktop.status",
            "--extended-states",
            "tests/state/desktop.extended_states",
        ])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("not installed"));
}
