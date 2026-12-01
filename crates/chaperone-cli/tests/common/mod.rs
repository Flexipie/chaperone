//! Shared by the CLI's integration tests.

use std::path::Path;

/// Restamps lane `id` in the ledger at `db` with `pipeline`, as a lane
/// claimed while it was the default: a claim stamps lean2, lean1 or v21 now.
/// A retired pipeline this binary no longer carries gets a made-up hash.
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
