//! Shared by the CLI's integration tests.

use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

/// Restamps lane `id` in the ledger at `db` with `pipeline`, as a lane
/// claimed while it was the default: a claim stamps lean2, lean1 or v21 now.
/// A retired pipeline this binary no longer carries gets a made-up hash.
#[allow(dead_code)]
pub fn restamp(db: &Path, id: i64, pipeline: &str) {
    let doc = chaperone_core::pipeline::by_id(pipeline);
    rusqlite::Connection::open(db)
        .unwrap()
        .execute(
            "UPDATE lanes SET pipeline_id = ?1, pipeline_hash = ?2 WHERE id = ?3",
            rusqlite::params![pipeline, doc.map_or("retired", |d| &d.hash), id],
        )
        .unwrap();
}

/// The caller's `PATH` with the real git's directory first: macOS's
/// `/usr/bin/git` is an xcrun shim that triples the cost of a call (#469).
/// Unchanged where `xcrun` names no git.
#[allow(dead_code)]
pub fn path() -> &'static str {
    static PATH: LazyLock<String> = LazyLock::new(|| {
        let path = std::env::var("PATH").unwrap();
        let found = Command::new("xcrun").args(["-f", "git"]).output();
        let git = found.ok().filter(|out| out.status.success());
        let git = git.map(|out| String::from_utf8(out.stdout).unwrap());
        match git
            .as_deref()
            .and_then(|git| Path::new(git.trim()).parent())
        {
            Some(dir) => format!("{}:{path}", dir.display()),
            None => path,
        }
    });
    &PATH
}
