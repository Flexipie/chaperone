//! `chaperone evidence show <ref>`: a stored file's text, hashed again
//! (`Evidence::get`).

use std::io::ErrorKind;
use std::path::Path;

use chaperone_core::ledger::{Evidence, LedgerError, Refusal};

use crate::output::{self, CliError, Outcome};

pub fn show(db: &Path, reference: &str) -> Result<Outcome, CliError> {
    let store = Evidence::beside(db);
    let text = store
        .resolve(reference)
        .and_then(|hash| store.get(&hash))
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => CliError::from(Refusal::NotFoundRef {
                entity: "evidence",
                reference: reference.into(),
            }),
            ErrorKind::InvalidInput => Refusal::InvalidInput(e.to_string()).into(),
            _ => LedgerError::from(e).into(),
        })?;
    Ok(output::write_text(&text))
}
