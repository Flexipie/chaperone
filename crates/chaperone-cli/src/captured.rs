//! `work captures` (#897): commits and pushes what a lane's UI change looks like, and says it in
//! the PR text. Where this machine cannot make them, another does, over `suites` (#896).

use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

use chaperone_core::captures::{Ask, Captures, File, Kind, Shown, Side, Wanted};
use chaperone_core::card::Card;
use chaperone_core::child;
use chaperone_core::git;
use chaperone_core::glob::glob;
use chaperone_core::ledger::{Actor, Ledger, LedgerError};
use chaperone_core::merge::short;
use chaperone_core::pipeline::Fact;
use chaperone_core::work::WorkItem;
use serde::Deserialize;
use serde_json::json;

use crate::checks::{
    FORGE_TIMEOUT, RUN_TIMEOUT, ancestor, encoded, harness_git, merge_base, own_change_since,
    real_base, refuse,
};
use crate::output::{CliError, Outcome};
use crate::work::{observed_head, one};
use crate::worktree::{code_globs, shoot};

pub const HEAD: &str = "\nCaptures ";
const SCREENS: usize = 20;
const LINE_CHARS: usize = 200;
const REASON_CHARS: usize = 500;
/// GitHub takes no file over 100 MB.
const FILE_BYTES: u64 = 50 << 20;
/// A reason that names one of these blames the machine, where another can make them.
const NO_REASON: [&str; 4] = ["simulator", "emulator", "this machine", "xcode"];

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
    after: Option<String>,
    open: Option<String>,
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
    let Some(profile) = profile.filter(|p| !p.ui.is_empty()) else {
        return Err(refuse(
            "the base profile has no `[ui] paths`: this repo's lanes give no captures".into(),
        ));
    };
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
            let why = line("the reason", &why, REASON_CHARS)?;
            let said = why.to_lowercase();
            if let Some(blamed) = NO_REASON.iter().find(|word| said.contains(*word)) {
                return Err(refuse(format!(
                    "\"{blamed}\" is no reason: a machine that has a simulator makes them. Give each \
                     screen `open` in place of `before` and `after` (the --help has the form)"
                )));
            }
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
            captures.reason = Some(why);
        }
        Ok(screens) => {
            let screens: Screens = serde_json::from_str(&screens)
                .map_err(|e| refuse(format!("captures JSON: {e}")))?;
            if screens.screens.iter().any(|s| s.open.is_some()) {
                let before = merge_base(wt, &profile.commit, &captures.at)?;
                return ask_for(ledger, db, &item, (before, captures.at), screens, actor);
            }
            let sources = checked(screens, &mut captures.files)?;
            // Before the push, which cannot be taken back.
            ledger.work_captures(actor, id, &captures, true)??;
            let (repo, branch) = place(&item)?;
            let files: Vec<_> = captures
                .files
                .iter()
                .map(|f| &*f.path)
                .zip(&sources)
                .collect();
            let commit = push(db, wt, &branch, &files, &captures.shows, None)?;
            link(&mut captures.files, &repo, &commit);
            (captures.commit, captures.branch) = (Some(commit), Some(branch));
        }
    }
    ledger.work_captures(actor, id, &captures, false)??;
    one(json!({"work_id": id, "captures": captures}))
}

/// Stores the screens another machine is to show, and pushes the lane's commit for it to fetch.
fn ask_for(
    ledger: &Ledger,
    db: &Path,
    item: &WorkItem,
    (before, at): (String, String),
    screens: Screens,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    let wt = Path::new(item.worktree_path.as_deref().unwrap_or_default());
    let shoot = shoot(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT)?;
    let shoot = shoot.ok_or_else(|| {
        refuse("the base profile has no `[captures]` command that opens a screen".into())
    })?;
    if shoot.needs.lacks().is_none() {
        let argv = shoot.command.join(" ");
        return Err(refuse(format!(
            "this machine has what the captures need: make them here (the profile's command is \
             `{argv}`) and give the files"
        )));
    }
    let wanted = screens.screens.into_iter().map(|s| match s {
        Screen {
            label,
            before: None,
            after: None,
            open: Some(open),
            new,
            moves,
        } => Ok(Wanted {
            label: label.trim().into(),
            open: open.trim().into(),
            new,
            moves: moves.map(|m| m.trim().into()),
        }),
        s => Err(refuse(format!(
            "{}: a screen has `open` or files, and all screens the same",
            s.label
        ))),
    });
    let ask = Ask {
        at,
        before,
        branch: place(item)?.1,
        screens: wanted.collect::<Result<_, _>>()?,
        needs: json!(shoot.needs),
        failed: None,
    };
    check(&ask)?;
    // Before the push, which cannot be taken back.
    ledger.work_capture_ask(actor, item.id, &ask, true)??;
    push(db, wt, &ask.branch, &[], &ask.at, Some(&ask.at))?;
    ledger.work_capture_ask(actor, item.id, &ask, false)??;
    one(json!({"work_id": item.id, "capture_ask": ask,
        "next": "go on with `chaperone verify`: a machine that has a simulator makes them meanwhile"}))
}

/// An ask as a lane may store it, which the machine that runs it checks again.
pub fn check(ask: &Ask) -> Result<(), CliError> {
    if !(1..=SCREENS).contains(&ask.screens.len()) {
        return Err(refuse(format!("give 1 to {SCREENS} screens")));
    }
    for s in &ask.screens {
        let said = [
            ("a label", Some(&s.label)),
            ("`open`", Some(&s.open)),
            ("`moves`", s.moves.as_ref()),
        ];
        for (what, text) in said {
            if let Some(text) = text
                && line(what, text, LINE_CHARS)? != *text
            {
                return Err(refuse(format!("{what} has space around it")));
            }
        }
    }
    Ok(())
}

/// Each screen of `ask` by its number from 1, once for each side it has.
pub fn sides(ask: &Ask) -> impl Iterator<Item = (usize, Side, &Wanted)> {
    (1..).zip(&ask.screens).flat_map(|(n, s)| {
        let sides = [Side::Before, Side::After].into_iter().skip(s.new as usize);
        sides.map(move |side| (n, side, s))
    })
}

/// The files of `ask`, whose types are `exts` in the order of [`sides`].
pub fn files_of(ask: &Ask, exts: &[String]) -> Result<Vec<File>, CliError> {
    let file = |(at, (n, side, s)): (usize, (usize, Side, &Wanted))| {
        let ext = exts.get(at).map_or("", |e| e);
        let kind = match ext {
            "png" | "jpg" | "webp" => Kind::Picture,
            "mp4" | "mov" | "webm" if s.moves.is_some() => Kind::Video,
            _ => {
                let why = "a screen has a picture, or with `moves` a video";
                return Err(refuse(format!("{}: {ext:?}: {why}", s.label)));
            }
        };
        let name = side.name();
        Ok(File {
            path: format!("{n}-{name}.{ext}"),
            url: String::new(),
            kind,
            side,
            label: s.label.clone(),
            moves: s.moves.clone().filter(|_| kind == Kind::Video),
        })
    };
    sides(ask).enumerate().map(file).collect()
}

/// Stores the commit and the types of the files another machine made of `ask`, or how it failed.
pub fn arrived(
    ledger: &Ledger,
    item: &WorkItem,
    ask: &Ask,
    made: Result<(String, Vec<String>), String>,
) -> Result<(), CliError> {
    let holder = Actor {
        agent: item.agent.clone(),
        session: item.session.clone(),
    };
    let (commit, exts) = match made {
        Ok(made) => made,
        Err(why) => {
            let failed = Some(why);
            let ask = Ask {
                failed,
                ..ask.clone()
            };
            ledger.work_capture_ask(&holder, item.id, &ask, false)??;
            return Ok(());
        }
    };
    let mut files = files_of(ask, &exts)?;
    link(&mut files, &place(item)?.0, &commit);
    // The lane may have gone on since, with the same UI.
    let now = observed_head(item.worktree_path.as_deref(), item.branch.as_deref())?;
    let now = match now {
        Some(now) if holds(item, ask, &now)? => now,
        _ => ask.at.clone(),
    };
    let captures = Captures {
        at: now,
        shows: ask.at.clone(),
        commit: Some(commit),
        branch: Some(ask.branch.clone()),
        files,
        reason: None,
    };
    ledger.work_captures(&holder, item.id, &captures, false)??;
    Ok(())
}

/// Whether `head` has the UI that `ask` is to show.
fn holds(item: &WorkItem, ask: &Ask, head: &str) -> Result<bool, CliError> {
    if ask.at == head {
        return Ok(true);
    }
    let wt = Path::new(item.worktree_path.as_deref().unwrap_or_default());
    let profile = code_globs(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT)?;
    Ok(profile.is_some_and(|p| {
        let is_ui = |path: &str| p.ui.iter().any(|g| glob(g, path));
        !own_change_since(wt, &ask.at, p.base, head, is_ui)
    }))
}

/// The lane's ask that `head` waits for.
pub fn open(ledger: &Ledger, item: &WorkItem, head: &str) -> Result<Option<Ask>, CliError> {
    Ok(match ledger.lane_capture_ask(item.id)? {
        Some(ask) if holds(item, &ask, head)? => Some(ask),
        _ => None,
    })
}

/// Ends an ask that `head`, whose wait for CI starts, has another UI than: no machine answers it,
/// so the wait would never be over.
pub fn end_stale(
    ledger: &Ledger,
    item: &WorkItem,
    head: &str,
    actor: &Actor,
) -> Result<(), CliError> {
    let ask = ledger.lane_capture_ask(item.id)?;
    let Some(mut ask) = ask.filter(|a| a.failed.is_none()) else {
        return Ok(());
    };
    if !holds(item, &ask, head)? {
        ask.failed = Some(format!("the lane's UI changed by {}", short(head)));
        ledger.work_capture_ask(actor, item.id, &ask, false)??;
    }
    Ok(())
}

/// The repo of `item`'s captures, and their branch.
fn place(item: &WorkItem) -> Result<(String, String), CliError> {
    match (&item.repo_slug, &item.branch) {
        (Some(repo), Some(lane)) => Ok((repo.clone(), format!("captures/{lane}"))),
        _ => Err(refuse("the lane has no repo or no branch recorded".into())),
    }
}

fn link(files: &mut [File], repo: &str, commit: &str) {
    for file in files {
        file.url = format!("https://github.com/{repo}/blob/{commit}/{}", file.path);
    }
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
        let after = screen.after;
        let after = after.ok_or_else(|| refuse(format!("{label}: it has no `after`")))?;
        let before = screen.before.map(|path| (Side::Before, path));
        for (side, from) in before.into_iter().chain([(Side::After, after)]) {
            let (kind, ext) = kind(&from)?;
            if kind == Kind::Video && moves.is_none() {
                return Err(refuse(format!(
                    "{label}: a video needs `moves`, what moves in it; where nothing does, give a \
                     picture"
                )));
            }
            files.push(File {
                path: format!("{}-{}.{ext}", i + 1, side.name()),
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
pub fn kind(path: &str) -> Result<(Kind, &'static str), CliError> {
    let bad = |why: &str| refuse(format!("{path}: {why}"));
    let mut start = Vec::new();
    let file = std::fs::File::open(path).map_err(|e| bad(&e.to_string()))?;
    let meta = file.metadata().map_err(|e| bad(&e.to_string()))?;
    if !meta.is_file() {
        return Err(bad("not a file"));
    }
    if meta.len() > FILE_BYTES {
        return Err(bad("larger than 50 MB"));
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

/// Commits only `files` (each a name and where it is read from) to `branch` in the clone `dir` and
/// pushes that, never with force: the commit the captures before these are in stays. `with` is a
/// commit GitHub gets too.
pub fn push(
    db: &Path,
    dir: &Path,
    branch: &str,
    files: &[(&str, &String)],
    shows: &str,
    with: Option<&str>,
) -> Result<String, CliError> {
    let forge = || Instant::now() + FORGE_TIMEOUT;
    let git =
        |args: &[&str]| harness_git(dir, args, forge()).map(|(out, _)| out.trim().to_string());
    let to = format!("refs/heads/{branch}");
    let index = std::path::absolute(db).map_err(LedgerError::from)?;
    let index = index.with_file_name(format!("captures-{}.index", std::process::id()));
    let _ = std::fs::remove_file(&index);
    let on_index = |args: &[&str]| {
        let ran = git::git_on(&index, dir, args, forge(), 4096);
        let ran = ran.map_err(|_| refuse(format!("git {} failed on the captures", args[0])))?;
        Ok::<_, CliError>(String::from_utf8_lossy(&ran.0).trim().to_string())
    };
    for (name, from) in files {
        let from = std::fs::canonicalize(from).map_err(LedgerError::from)?;
        let blob = git(&[
            "hash-object",
            "-w",
            "--no-filters",
            "--",
            &from.to_string_lossy(),
        ])?;
        let entry = format!("100644,{blob},{name}");
        on_index(&["update-index", "--add", "--cacheinfo", &entry])?;
    }
    let tree = on_index(&["write-tree"])?;
    let _ = std::fs::remove_file(&index);
    let what = if with.is_some() {
        "ask for captures"
    } else {
        "captures"
    };
    let message = format!("{what} of {}", short(shows));
    let mut args = vec!["commit-tree", &tree, "-m", &message];
    let tip = git(&["ls-remote", "origin", &to])?;
    let tip = tip.split_whitespace().next().unwrap_or_default();
    if !tip.is_empty() {
        git(&["fetch", "-q", "--no-tags", "origin", &to])?;
        args.extend(["-p", tip]);
    }
    args.extend(with.into_iter().flat_map(|sha| ["-p", sha]));
    let commit = git(&args)?;
    git(&["push", "origin", &format!("{commit}:{to}")])?;
    Ok(commit)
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
    let gone = |s: &Shown| s.gone == Some(true) && !s.out_of_date && s.captures.reason.is_none();
    let wanted = due || shown.as_ref().is_some_and(gone);
    let open = open(ledger, &item, head)?.filter(|_| wanted);
    let what = match &shown {
        _ if let Some(ask) = open => match ask.failed {
            Some(why) => format!("no machine made its captures: {why}"),
            None => return Ok(None),
        },
        Some(s) if wanted => {
            format!("its captures do not stand: {}", s.title())
        }
        None if due => "it has no captures and no reason for none".into(),
        _ => return Ok(None),
    };
    Ok(Some(format!(
        "the lane changes the UI, and {what}. Run `chaperone work captures {work} <file>`, with the files \
         or with screens another machine is to show, or `--none \"<why>\"` (its --help has the form), \
         then verify again: that needs no commit"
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
