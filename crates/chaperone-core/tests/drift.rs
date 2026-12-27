use std::collections::BTreeSet;
use std::path::Path;

use chaperone_core::ledger::EventKind;

/// Backticked kinds in the first column of the `Kind` tables under a `## `
/// heading, up to the next one.
fn kinds(doc: &str, heading: &str) -> BTreeSet<String> {
    let section = doc
        .split("\n## ")
        .find(|s| s.starts_with(heading))
        .unwrap_or_else(|| panic!("events.md has no ## {heading}"));
    let mut found = BTreeSet::new();
    let mut in_kind_table = false;
    for line in section.lines() {
        let Some(first) = line.strip_prefix('|').and_then(|l| l.split('|').next()) else {
            in_kind_table = false;
            continue;
        };
        if first.trim() == "Kind" {
            in_kind_table = true;
        } else if in_kind_table {
            found.extend(first.split('`').skip(1).step_by(2).map(String::from));
        }
    }
    found
}

#[test]
fn event_kinds_match_events_md() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/events.md");
    let doc = std::fs::read_to_string(path).unwrap();
    let ours: BTreeSet<String> = EventKind::ALL.iter().map(|k| k.as_str().into()).collect();
    assert_eq!(ours, kinds(&doc, "M1 kinds"));
    for kind in EventKind::ALL {
        assert_eq!(kind.as_str().parse::<EventKind>(), Ok(*kind));
    }
    let reserved = kinds(&doc, "Reserved");
    assert!(reserved.len() > 20, "{reserved:?}");
    for kind in reserved {
        assert!(kind.parse::<EventKind>().is_err(), "reserved {kind} parses");
    }
}

#[test]
fn the_interface_docs_stay_within_their_size() {
    let docs = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs"));
    let groups = std::fs::read_dir(docs.join("cli-contract")).unwrap();
    let mut contract: Vec<_> = groups.map(|f| f.unwrap().path()).collect();
    contract.push(docs.join("cli-contract.md"));
    for (name, files, most) in [
        ("cli-contract.md and docs/cli-contract/", contract, 25_000),
        ("events.md", vec![docs.join("events.md")], 35_000),
    ] {
        let texts = files.iter().map(|f| std::fs::read_to_string(f).unwrap());
        let size: usize = texts.map(|t| t.chars().count()).sum();
        assert!(
            size <= most,
            "docs/{name} has {size} characters, over its {most}: put the detail in the command's \
             --help, or in a comment beside the code that enforces it"
        );
    }
}
