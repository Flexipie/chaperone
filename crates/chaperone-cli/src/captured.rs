//! `work captures` (#897): commits and pushes what a lane's UI change looks like, and says it in
//! the PR text.

use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

use chaperone_core::bots;
use chaperone_core::captures::{Captures, File, Kind, Shown, Side};
use chaperone_core::card::Card;
use chaperone_core::child;
use chaperone_core::git;
use chaperone_core::ledger::{Actor, Ledger, LedgerError};
use chaperone_core::merge::short;
use chaperone_core::pipeline::Fact;
use chaperone_core::work::WorkItem;
use serde::Deserialize;
use serde_json::json;

use crate::checks::{
    FORGE_TIMEOUT, RUN_TIMEOUT, ancestor, encoded, harness_git, real_base, refuse,
};
use crate::output::{CliError, Outcome};
use crate::work::{observed_head, one};
use crate::worktree::code_globs;

pub const HEAD: &str = "\nCaptures ";
const SCREENS: usize = 20;
const LINE_CHARS: usize = 200;
const REASON_CHARS: usize = 500;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Screens {
    screens: Vec<Screen>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Screen {
    label: String,
    before: Option<String>,
    after: String,
    #[serde(default)]
    new: bool,
    moves: Option<String>,
}

/// `screens` is the JSON of them, or why there are none.
pub fn store(
    ledger: &Ledger,
    db: &Path,
    id: i64,
    screens: Result<String, String>,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    let item = ledger.work_get(id, &ledger.now()?)??;
    let shows = observed_head(item.worktree_path.as_deref(), item.branch.as_deref())?;
    let shows = shows.ok_or_else(|| refuse(format!("work item {id} has no worktree to show")))?;
    let wt = Path::new(item.worktree_path.as_deref().unwrap_or_default());
    real_base(item.repo_slug.as_deref(), wt, None)?;
    let profile = code_globs(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT)?;
    if profile.is_none_or(|p| p.ui.is_empty()) {
        return Err(refuse(
            "the base profile has no `[ui] paths`: this repo's lanes give no captures".into(),
        ));
    }
    let mut captures = Captures {
        shows: shows.clone(),
        at: shows,
        commit: None,
        branch: None,
        files: Vec::new(),
        reason: None,
    };
    match screens {
        Err(why) => {
            // The PR still has the UI that those of an earlier commit show, unless the lane
            // dropped it. Those of this one are withdrawn.
            let earlier = ledger.lane_captures(id)?;
            let earlier =
                earlier.filter(|c| c.shows != captures.at && ancestor(wt, &c.shows, &captures.at));
            if let Some(earlier) = earlier.filter(|c| !c.files.is_empty()) {
                captures = Captures {
                    at: captures.at,
                    ..earlier
                };
            }
            captures.reason = Some(line("the reason", &why, REASON_CHARS)?);
        }
        Ok(screens) => {
            let screens: Screens = serde_json::from_str(&screens)
                .map_err(|e| refuse(format!("captures JSON: {e}")))?;
            let sources = checked(screens, &mut captures.files)?;
            if bots::reads_every_repo(&item) {
                let why = "this run reads private repos, and no check reads what a picture shows: give \
                           `--none \"<why>\"`";
                return Err(refuse(why.into()));
            }
            // Before the push, which cannot be taken back.
            ledger.work_captures(actor, id, &captures, true)??;
            push(db, &item, wt, &sources, &mut captures)?;
        }
    }
    ledger.work_captures(actor, id, &captures, false)??;
    one(json!({"work_id": id, "captures": captures}))
}

fn line(what: &str, text: &str, most: usize) -> Result<String, CliError> {
    let text = text.trim();
    let n = text.chars().count();
    if n == 0 || n > most || text.contains(char::is_control) {
        let why = format!("{what} must be one line of 1 to {most} characters");
        return Err(refuse(why));
    }
    Ok(text.into())
}

/// Fills `files` and returns the path each is read from.
fn checked(screens: Screens, files: &mut Vec<File>) -> Result<Vec<String>, CliError> {
    let screens = screens.screens;
    if !(1..=SCREENS).contains(&screens.len()) {
        let why = format!("give 1 to {SCREENS} screens, or `--none \"<why>\"`");
        return Err(refuse(why));
    }
    let mut sources = Vec::new();
    for (i, screen) in screens.into_iter().enumerate() {
        let label = line("a label", &screen.label, LINE_CHARS)?;
        if screen.new == screen.before.is_some() {
            return Err(refuse(format!(
                "{label}: a changed screen has `before` and `after`, a new one `new` true and only \
                 `after`"
            )));
        }
        let moves = screen.moves.map(|m| line("`moves`", &m, LINE_CHARS));
        let moves = moves.transpose()?;
        let before = screen.before.map(|path| (Side::Before, "before", path));
        for (side, name, from) in before
            .into_iter()
            .chain([(Side::After, "after", screen.after)])
        {
            let (kind, ext) = kind(&from)?;
            if kind == Kind::Video && moves.is_none() {
                return Err(refuse(format!(
                    "{label}: a video needs `moves`, what moves in it; where nothing does, give a \
                     picture"
                )));
            }
            files.push(File {
                path: format!("{}-{name}.{ext}", i + 1),
                url: String::new(),
                kind,
                side,
                label: label.clone(),
                moves: moves.clone().filter(|_| kind == Kind::Video),
            });
            sources.push(from);
        }
    }
    Ok(sources)
}

/// By its first bytes: a push is public in a public repo, so no other file may pass for a capture.
fn kind(path: &str) -> Result<(Kind, &'static str), CliError> {
    let bad = |why: &str| refuse(format!("{path}: {why}"));
    let mut start = Vec::new();
    let file = std::fs::File::open(path).map_err(|e| bad(&e.to_string()))?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(bad("not a file"));
    }
    let read = file.take(12).read_to_end(&mut start);
    read.map_err(|e| bad(&e.to_string()))?;
    let at = |from: usize, bytes: &[u8]| start.get(from..).is_some_and(|s| s.starts_with(bytes));
    Ok(match () {
        () if at(0, b"\x89PNG\r\n\x1a\n") => (Kind::Picture, "png"),
        () if at(0, b"\xff\xd8\xff") => (Kind::Picture, "jpg"),
        () if at(0, b"RIFF") && at(8, b"WEBP") => (Kind::Picture, "webp"),
        () if at(0, b"\x1a\x45\xdf\xa3") => (Kind::Video, "webm"),
        () if at(4, b"ftypqt") => (Kind::Video, "mov"),
        () if [&b"ftypiso"[..], b"ftypmp4", b"ftypM4V", b"ftypavc1"]
            .iter()
            .any(|brand| at(4, brand)) =>
        {
            (Kind::Video, "mp4")
        }
        () => {
            return Err(bad(
                "neither a png, jpg or webp picture nor an mp4, mov or webm video",
            ));
        }
    })
}

/// Only `sources`, and never with force: the commit the captures before these are in stays.
fn push(
    db: &Path,
    item: &WorkItem,
    wt: &Path,
    sources: &[String],
    captures: &mut Captures,
) -> Result<(), CliError> {
    let (Some(repo), Some(lane)) = (&item.repo_slug, &item.branch) else {
        return Err(refuse("the lane has no repo or no branch recorded".into()));
    };
    let forge = || Instant::now() + FORGE_TIMEOUT;
    let git = |args: &[&str]| harness_git(wt, args, forge()).map(|(out, _)| out.trim().to_string());
    let branch = format!("captures/{lane}");
    let to = format!("refs/heads/{branch}");
    let index = std::path::absolute(db).map_err(LedgerError::from)?;
    let name = format!("captures-{}-{}.index", item.id, std::process::id());
    let index = index.with_file_name(name);
    let _ = std::fs::remove_file(&index);
    let on_index = |args: &[&str]| {
        let ran = git::git_on(&index, wt, args, forge(), 4096);
        let ran = ran.map_err(|_| refuse(format!("git {} failed on the captures", args[0])))?;
        Ok::<_, CliError>(String::from_utf8_lossy(&ran.0).trim().to_string())
    };
    for (file, from) in captures.files.iter().zip(sources) {
        let from = std::fs::canonicalize(from).map_err(LedgerError::from)?;
        let blob = git(&[
            "hash-object",
            "-w",
            "--no-filters",
            "--",
            &from.to_string_lossy(),
        ])?;
        let entry = format!("100644,{blob},{}", file.path);
        on_index(&["update-index", "--add", "--cacheinfo", &entry])?;
    }
    let tree = on_index(&["write-tree"])?;
    let _ = std::fs::remove_file(&index);
    let message = format!("captures of {}", short(&captures.shows));
    let mut args = vec!["commit-tree", &tree, "-m", &message];
    let tip = git(&["ls-remote", "origin", &to])?;
    let tip = tip.split_whitespace().next().unwrap_or_default();
    if !tip.is_empty() {
        git(&["fetch", "-q", "--no-tags", "origin", &to])?;
        args.extend(["-p", tip]);
    }
    let commit = git(&args)?;
    git(&["push", "origin", &format!("{commit}:{to}")])?;
    for file in &mut captures.files {
        file.url = format!("https://github.com/{repo}/blob/{commit}/{}", file.path);
    }
    (captures.commit, captures.branch) = (Some(commit), Some(branch));
    Ok(())
}

/// Asks GitHub whether the branch in `repo` still has the commit of `shown`.
pub fn ask(shown: &mut Shown, repo: &str) -> Result<(), String> {
    let (Some(commit), Some(branch)) = (&shown.captures.commit, &shown.captures.branch) else {
        return Ok(());
    };
    let path = format!("repos/{repo}/compare/{commit}...{}", encoded(branch));
    let args = ["api", &path, "--jq", ".status"];
    let gone = match child::cli("gh", OsStr::new("gh"), &args, FORGE_TIMEOUT, "") {
        Ok(status) => match status.trim() {
            "ahead" | "identical" => false,
            "behind" | "diverged" => true,
            other => return Err(format!("gh api compare: {other:?}")),
        },
        Err(why) if why.contains("HTTP 404") => true,
        Err(why) => return Err(why),
    };
    shown.gone = Some(gone);
    Ok(())
}

fn on(ledger: &Ledger, item: &WorkItem, head: &str) -> Result<Option<Shown>, CliError> {
    let Some(mut shown) = Card::of(ledger, item.id, Some(head))?.captures else {
        return Ok(None);
    };
    ask(&mut shown, item.repo_slug.as_deref().unwrap_or_default()).map_err(CliError::Internal)?;
    Ok(Some(shown))
}

/// Why the lane is not ready on `head` for want of captures.
pub fn missing(ledger: &Ledger, work: i64, head: &str) -> Result<Option<String>, CliError> {
    let item = ledger.work_get(work, &ledger.now()?)??;
    let due = ledger.project(work, Some(head))?;
    let due = due.get("captures.due") == &Fact::Bool(true);
    let shown = on(ledger, &item, head)?;
    let what = match &shown {
        Some(s) if due || s.gone == Some(true) && !s.out_of_date && s.captures.reason.is_none() => {
            format!("its captures do not stand: {}", s.title())
        }
        None if due => "it has no captures and no reason for none".into(),
        _ => return Ok(None),
    };
    Ok(Some(format!(
        "the lane changes the UI, and {what}. Run `chaperone work captures {work} <file>`, or `--none \
         \"<why>\"` (its --help has the form), then verify again: that needs no commit"
    )))
}

pub fn section(ledger: &Ledger, item: &WorkItem, head: &str) -> Result<String, CliError> {
    let Some(shown) = on(ledger, item, head)? else {
        return Ok(String::new());
    };
    let colon = if shown.files().is_empty() { "" } else { ":" };
    let mut text = format!("{HEAD}{}{colon}\n", shown.title());
    for file in shown.files() {
        let url = &file.url;
        text += &match file.kind {
            Kind::Picture => format!(
                "- {}: [picture]({url})\n\n  ![]({url}?raw=true)\n",
                file.said()
            ),
            Kind::Video => format!("- {}: [video]({url})\n", file.said()),
        };
    }
    Ok(text)
}
