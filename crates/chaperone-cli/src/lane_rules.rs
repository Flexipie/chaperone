//! Tells a lane which of the repo's rule files match its files and that it has not read (#747).
//! It never refuses: what goes wrong is said in the text.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use chaperone_core::ledger::{Evidence, Ledger, LedgerError};
use chaperone_core::review::{RULES_BYTES, RuleFile};
use chaperone_core::usage::files_read;

use crate::checks::{RUN_TIMEOUT, plan_text};
use crate::entry::glob;
use crate::output::{CliError, ErrorBody};
use crate::said::transcript;
use crate::worktree::{repo_rules, why};

/// The rule files for some paths that the lane has not read, each with why it applies.
struct Unread {
    files: Vec<(RuleFile, String)>,
    /// False when this session's reads cannot be seen: then `files` is all that match.
    known: bool,
}

/// For the files the plan at `path` names.
pub fn for_plan(ledger: &Ledger, work: i64, path: &Path) -> Option<String> {
    tell(worktree(ledger, work).and_then(|wt| {
        let named = named(&plan_text(path)?, &wt);
        unread(&wt, &named)
    }))
}

/// For the files the lane's newest `check run diff` measured.
pub fn for_diff(ledger: &Ledger, db: &Path, work: i64) -> Option<String> {
    tell(of_diff(ledger, db, work))
}

/// What `verify` ends with.
pub fn note(ledger: &Ledger, db: &Path, work: i64) -> Option<String> {
    let Unread { files, known } = match of_diff(ledger, db, work) {
        Ok(unread) => unread,
        Err(e) => return Some(failed(&e)),
    };
    let names: Vec<_> = files.iter().map(|(f, _)| format!("`{}`", f.path)).collect();
    let names = (!names.is_empty()).then(|| names.join(", "))?;
    Some(match known {
        true => format!(
            "a note, it blocks nothing: rule files that match this lane's files and that it never \
             read: {names}"
        ),
        false => format!(
            "a note, it blocks nothing: rule files that match this lane's files, which of them it \
             read is not known: {names}"
        ),
    })
}

fn worktree(ledger: &Ledger, work: i64) -> Result<PathBuf, CliError> {
    let item = ledger.work_get(work, &ledger.now()?)??;
    Ok(item.worktree_path.unwrap_or_default().into())
}

fn of_diff(ledger: &Ledger, db: &Path, work: i64) -> Result<Unread, CliError> {
    let files = match ledger.lane_files(&Evidence::beside(db), work)? {
        Some(measured) => measured.files.map_err(LedgerError::from)?,
        None => Vec::new(),
    };
    let files: Vec<_> = files.into_iter().map(|f| f.path).collect();
    unread(&worktree(ledger, work)?, &files)
}

fn unread(wt: &Path, changed: &[String]) -> Result<Unread, CliError> {
    let changed: Vec<_> = changed.iter().map(String::as_str).collect();
    let deadline = Instant::now() + RUN_TIMEOUT;
    let (found, _) = repo_rules(Path::new("git"), wt, deadline, &changed)?;
    let read = if found.is_empty() {
        None
    } else {
        read_here(wt)
    };
    let files = found.into_iter().filter(|f| {
        let at = real(&wt.join(&f.path));
        let seen = |r: &PathBuf| glob(&r.to_string_lossy(), &at.to_string_lossy());
        !read.iter().flatten().any(seen)
    });
    let files = files.map(|f| {
        let why = why(&f, &changed);
        (f, why)
    });
    Ok(Unread {
        files: files.collect(),
        known: read.is_some(),
    })
}

/// What the lane's Claude sessions read; None when no transcript shows it, as for codex and cursor.
fn read_here(wt: &Path) -> Option<BTreeSet<PathBuf>> {
    let chat = std::env::var("CLAUDE_CODE_SESSION_ID").ok()?;
    let chat = transcript(&chat)?;
    let read = files_read(chat.parent()?, wt.to_str()?).ok()??;
    Some(read.iter().map(|p| real(p)).collect())
}

/// Claude Code names a file behind a link by its own path.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.into())
}

fn failed(e: &CliError) -> String {
    let why = ErrorBody::from_cli(e).message;
    format!("the repo's rule files for this lane could not be listed: {why}")
}

fn tell(unread: Result<Unread, CliError>) -> Option<String> {
    let Unread { files, known } = match unread {
        Ok(unread) => unread,
        Err(e) => return Some(failed(&e)),
    };
    if files.is_empty() {
        return None;
    }
    let mut text = String::from(match known {
        true => {
            "This repo has rule files for these files that you have not read. Read them before you \
             go on"
        }
        false => {
            "This repo has rule files for these files; which of them you have read is not known. \
             Read those you have not before you go on"
        }
    });
    text += " (one this checkout lacks is on the base branch):";
    let (mut bytes, mut past) = (0, Vec::new());
    for (file, why) in &files {
        if bytes >= RULES_BYTES {
            past.push(format!("`{}`", file.path));
            continue;
        }
        bytes += file.bytes;
        text += &format!("\n- `{}`: {why}", file.path);
    }
    if !past.is_empty() {
        text += &format!(
            "\nThese match too, past {} KiB in all; read what you need of them: {}",
            RULES_BYTES / 1024,
            past.join(", ")
        );
    }
    Some(text)
}

/// The words of a plan that are files of the worktree `wt`, or would be new ones in a folder it has.
fn named(plan: &str, wt: &Path) -> Vec<String> {
    let words = plan.split(|c: char| c.is_whitespace() || "`'\"()[]<>,;".contains(c));
    let paths = words.filter_map(|word| {
        let word = word.split(':').next()?.trim_end_matches('.');
        let word = word.strip_prefix("./").unwrap_or(word);
        let (path, at) = (Path::new(word), wt.join(word));
        let inside = path.components().all(|c| matches!(c, Component::Normal(_)));
        let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
        let new =
            !word.ends_with('/') && !at.exists() && folder.is_some_and(|f| wt.join(f).is_dir());
        (inside && (at.is_file() || new)).then(|| word.to_string())
    });
    paths.collect::<BTreeSet<_>>().into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_names_files_there_are_and_new_ones_in_a_folder_there_is() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        std::fs::create_dir_all(wt.join("src/deep")).unwrap();
        std::fs::write(wt.join("src/a.rs"), "").unwrap();
        std::fs::write(wt.join("top.toml"), "").unwrap();
        let plan = "Change `src/a.rs:12`, ./top.toml and add (src/deep/new.rs). Not src/deep, \
                    src/, and/or, new.rs, ../x.rs, /etc/hosts or https://x.y/z.\n";
        assert_eq!(named(plan, wt), ["src/a.rs", "src/deep/new.rs", "top.toml"]);
    }

    #[test]
    fn what_is_past_the_reviews_limit_is_named_apart() {
        let file = |path: &str, bytes| {
            let (path, text) = (path.into(), String::new());
            (RuleFile { path, text, bytes }, "w".to_string())
        };
        let files = vec![
            file("a", 1),
            file("b", RULES_BYTES),
            file("c", 1),
            file("d", 1),
        ];
        let told = tell(Ok(Unread { files, known: true })).unwrap();
        let (_, list) = told.split_once(":\n").unwrap();
        assert_eq!(
            list,
            "- `a`: w\n- `b`: w\n\
             These match too, past 32 KiB in all; read what you need of them: `c`, `d`"
        );
    }
}
