//! What `merge` asks of a PR whose base moved since its checks ran (#772).

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chaperone_core::child;
use chaperone_core::git;
use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::merge::short;
use chaperone_core::work::WorkItem;
use serde_json::Value;

use crate::checks::{
    DIFF_BYTES, RUN_TIMEOUT, forge_tip, harness_git, is_code, merge_base, none_here, real_base,
};
use crate::merge::SESSION_MARKERS;
use crate::output::{CliError, ErrorBody};
use crate::update;
use crate::worktree::{BaseCode, code_globs, declares};

const GH_TIMEOUT: Duration = Duration::from_secs(30);
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const ERRORS: usize = 5;
const ERROR_CHARS: usize = 600;

/// A PR's head and a commit of its base that `check run fits` passed for.
pub struct Pair {
    head: String,
    base: String,
}

/// The tip GitHub has of the repo's default branch, when `pr` targets that.
pub fn default_base(pr: &str) -> Result<Option<String>, String> {
    let (repo, n) = pr.split_once('#').unwrap_or_default();
    let v = gh(&format!("repos/{repo}/pulls/{n}"), "{base: .base.ref}")?;
    let (default, tip) = forge_tip(repo, None).map_err(message)?;
    Ok((v["base"] == default.as_str()).then_some(tip))
}

pub enum Fits {
    Yes,
    /// Nothing can prove it here, and why.
    Unproven(String),
    /// The proof ran for minutes, so what was read before it is old.
    Proved(Pair),
}

/// The open PR `repo#n` of lane `item`, at `head`.
pub struct Pr<'a> {
    pub item: &'a WorkItem,
    pub repo: &'a str,
    pub n: &'a str,
    pub head: &'a str,
}

struct Base {
    /// What code is and which CI jobs test it, by the default branch's profile.
    rule: Result<Option<BaseCode>, String>,
    /// Whether that profile has `[fits]`.
    fits: Result<bool, String>,
    tip: String,
    /// GitHub's merge of the PR and its base, which a `pull_request` run tests.
    test_merge: Option<String>,
}

impl Pr<'_> {
    /// Whether the PR may merge into the base as it is now. The proof runs only when the base
    /// moved with code, or it is not known that it did not; `proven` is the one that just ran.
    pub fn fits(
        &self,
        ledger: &Ledger,
        db: &Path,
        actor: &Actor,
        proven: Option<&Pair>,
        say: &dyn Fn(&str),
    ) -> Result<Fits, String> {
        let Some(wt) = self.item.worktree_path.as_deref().map(Path::new) else {
            return Ok(Fits::Unproven("the lane has no worktree".into()));
        };
        let base = self
            .base(wt)
            .map_err(|e| format!("the PR's base cannot be read: {e}"))?;
        if let Some(pair) = proven {
            if pair.head == self.head && !base.moved(wt, &pair.base)? {
                return Ok(Fits::Yes);
            }
            return Err(format!(
                "the PR was proven to fit the base at {}, which moved to {} meanwhile: run merge \
                 again",
                short(&pair.base),
                short(&base.tip)
            ));
        }
        if let Ok(false) = self.needs_proof(wt, &base) {
            return Ok(Fits::Yes);
        }
        if !base.fits? {
            return Ok(Fits::Unproven(
                "the base's profile has no [fits] commands".into(),
            ));
        }
        say(&format!(
            "The base moved since the checks of {}#{} ran: [fits] now builds the two together, \
             once a slot is free (`chaperone slot list`)",
            self.repo, self.n
        ));
        self.prove(ledger, db, actor)
    }

    /// The clone then has it too, and the default branch, whose profile holds the rules.
    fn base(&self, wt: &Path) -> Result<Base, String> {
        git::unpin();
        let real = real_base(Some(self.repo), wt, None).map_err(message);
        let (bin, until) = (Path::new("git"), Instant::now() + RUN_TIMEOUT);
        let rule = code_globs(bin, wt, until).map_err(|e| message(e.into()));
        let fits = declares(bin, wt, "fits", until).map_err(|e| message(e.into()));
        // The terminal UI reads other repos in this process meanwhile.
        git::unpin();
        real?;
        let v = gh(
            &format!("repos/{}/pulls/{}", self.repo, self.n),
            "{base: .base.ref, test_merge: .merge_commit_sha}",
        )?;
        let branch = v["base"].as_str().ok_or("gh api: the PR has no base")?;
        let (_, tip) = forge_tip(self.repo, Some(branch)).map_err(message)?;
        let until = Instant::now() + FETCH_TIMEOUT;
        let ours = format!("refs/remotes/origin/{branch}");
        if git::commit(Path::new("git"), wt, &ours, until)?.as_ref() != Some(&tip) {
            let refspec = format!("+refs/heads/{branch}:{ours}");
            let fetch = ["fetch", "-q", "--no-tags", "origin", &refspec];
            harness_git(wt, &fetch, until).map_err(message)?;
        }
        Ok(Base {
            rule,
            fits,
            tip,
            test_merge: v["test_merge"].as_str().map(String::from),
        })
    }

    fn needs_proof(&self, wt: &Path, base: &Base) -> Result<bool, String> {
        let from = merge_base(wt, &base.tip, self.head).map_err(message)?;
        if !base.changes_code(wt, &from, self.head)? {
            return Ok(false);
        }
        let tested = base.test_merge.as_deref().map(|m| self.tested(wt, base, m));
        let tested = tested.and_then(Result::ok).flatten();
        base.moved(wt, tested.as_ref().unwrap_or(&from))
    }

    /// The base the PR's `pull_request` runs tested, all of them passed, and with them each job
    /// that `[ci] tests` names: another run may be a title's lint. A retarget makes a new test
    /// merge and no new run, so one made after a run is not what that run tested.
    fn tested(&self, wt: &Path, base: &Base, test_merge: &str) -> Result<Option<String>, String> {
        let Ok(Some(rule)) = &base.rule else {
            return Ok(None);
        };
        let (bin, until) = (Path::new("git"), Instant::now() + RUN_TIMEOUT);
        // From the default branch, as a stack's layer below may have changed CI.
        let own = git::files_since(bin, wt, &rule.commit, self.head, until, DIFF_BYTES)?;
        let mut left = rule.ci_tests.clone();
        if own.iter().any(|f| rule.decides_ci(&f.path)) {
            return Ok(None);
        }
        if left.is_empty() {
            return Ok(None);
        }
        let made = gh(
            &format!("repos/{}/commits/{test_merge}", self.repo),
            "{at: .commit.committer.date, parents: [.parents[].sha]}",
        )?;
        let runs = gh(
            &format!(
                "repos/{}/actions/runs?event=pull_request&head_sha={}&per_page=100",
                self.repo, self.head
            ),
            "{total: .total_count, runs: [.workflow_runs[] | {id, conclusion, at: .created_at, \
             prs: [.pull_requests[].number]}]}",
        )?;
        let (Some(at), Some(all)) = (made["at"].as_str(), runs["runs"].as_array()) else {
            return Ok(None);
        };
        let of_it = |run: &Value| {
            ["success", "neutral", "skipped"]
                .iter()
                .any(|s| run["conclusion"] == *s)
                && run["at"].as_str().is_some_and(|ran| at < ran)
                && run["prs"].as_array().is_some_and(|prs| match &prs[..] {
                    [pr] => pr.as_u64() == self.n.parse().ok(),
                    _ => false,
                })
        };
        let whole = runs["total"] == all.len();
        let parents = &made["parents"];
        if !whole || !all.iter().all(of_it) || parents[1] != self.head {
            return Ok(None);
        }
        for run in all {
            let path = format!(
                "repos/{}/actions/runs/{}/jobs?per_page=100",
                self.repo, run["id"]
            );
            let passed = gh(
                &path,
                "[.jobs[] | select(.conclusion == \"success\") | .name]",
            )?;
            left.retain(|job| {
                !passed
                    .as_array()
                    .is_some_and(|p| p.iter().any(|j| j == job))
            });
        }
        if !left.is_empty() {
            return Ok(None);
        }
        Ok(parents[0].as_str().map(String::from))
    }

    /// Its own process: `git::pin` holds a base for a whole process, and the terminal UI's merges
    /// more than one PR.
    fn prove(&self, ledger: &Ledger, db: &Path, actor: &Actor) -> Result<Fits, String> {
        let work = self.item.id.to_string();
        let mut cmd = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
        cmd.arg("--db").arg(db);
        cmd.args(["check", "run", "fits", "--work", &work]);
        let named = [("--agent", &actor.agent), ("--session", &actor.session)];
        for (flag, name) in named {
            cmd.args(name.iter().flat_map(|name| [flag, name]));
        }
        // The flags say who merges; the session's own marks would have a paused orchestrator's
        // brake refuse what the owner said yes to.
        for var in SESSION_MARKERS
            .iter()
            .chain(&["DAISY_AGENT", "DAISY_SESSION"])
        {
            cmd.env_remove(var);
        }
        let out = cmd.stdin(Stdio::null()).output();
        let out = out.map_err(|e| format!("check run fits did not start: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let json = err.find('{').map_or("", |at| &err[at..]);
            let v: Value = serde_json::from_str(json).unwrap_or_default();
            let why = v["error"]["message"].as_str().unwrap_or(err.trim());
            return Err(format!(
                "the PR is not proven to build with the base as it is now: {why}"
            ));
        }
        let answer: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
        let ran = &answer["data"]["payload"];
        let (Some(head), Some(base)) = (ran["head_sha"].as_str(), ran["base"].as_str()) else {
            return Err("check run fits did not say what it ran on".into());
        };
        if head != self.head {
            return Err(format!(
                "the lane's branch is at {head}, not at the PR's {}, so nothing proves that the \
                 PR builds with the base as it is now",
                self.head
            ));
        }
        let pair = Pair {
            head: head.into(),
            base: base.into(),
        };
        if ran["result"] == "pass" {
            return Ok(Fits::Proved(pair));
        }
        if ran["outcome"] == "skipped" {
            return Err(format!(
                "the PR is not proven to build with the base as it is now: {}",
                none_here("fits", &ran["not_run"])
            ));
        }
        let conflict = ran["result"] == "conflict";
        let last = ran["commands"].as_array().and_then(|all| all.last());
        if !conflict && last.is_some_and(|last| last["exit"].is_null()) {
            return Err(format!(
                "[fits] was stopped before it ended, which says nothing about the PR: run merge \
                 again ({})",
                last.unwrap_or(&Value::Null)["argv"]
            ));
        }
        let what = if conflict {
            "no longer merges with it"
        } else {
            "merges with it but does not build with it"
        };
        let errors = match ran["why"].as_str() {
            Some(why) => errors(why),
            None => "its [fits] commands changed files of the checkout".into(),
        };
        let told = match update::tell_unfit(
            ledger,
            db,
            actor,
            self.item,
            (&pair.head, &pair.base),
            &format!("{what}: {errors}"),
            conflict,
        ) {
            Ok(told) => told,
            Err(why) => format!("The lane was not told ({why}): run merge again to tell it"),
        };
        Err(format!(
            "the base is at {}, and the PR {what}: {errors}. {told}. Only if this machine is to \
             blame (a full disk, a missing tool): `chaperone check run fits --work {work} --again`",
            short(&pair.base)
        ))
    }
}

/// The first lines that name an error, else the last ones.
fn errors(why: &str) -> String {
    let lines: Vec<_> = why
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let named = lines.iter().filter(|l| l.to_lowercase().contains("error"));
    let mut said: Vec<_> = named.take(ERRORS).copied().collect();
    if said.is_empty() {
        said = lines[lines.len().saturating_sub(ERRORS)..].to_vec();
    }
    let said = said.join("; ");
    let said = said.trim_end_matches('.');
    said.chars().take(ERROR_CHARS).collect()
}

impl Base {
    /// Whether the base brought code since `from`; a `from` it no longer holds did.
    fn moved(&self, wt: &Path, from: &str) -> Result<bool, String> {
        Ok(from != self.tip
            && (merge_base(wt, from, &self.tip).map_err(message)? != from
                || self.changes_code(wt, from, &self.tip)?))
    }

    fn changes_code(&self, wt: &Path, from: &str, to: &str) -> Result<bool, String> {
        let rule = self.rule.as_ref().map_err(Clone::clone)?.as_ref();
        let (code, not) = rule.map_or((&[][..], &[][..]), |r| (&r.code, &r.not_code));
        let until = Instant::now() + RUN_TIMEOUT;
        let files = git::files_since(Path::new("git"), wt, from, to, until, DIFF_BYTES)?;
        Ok(files.iter().any(|f| is_code(&f.path, code, not)))
    }
}

fn gh(path: &str, jq: &str) -> Result<Value, String> {
    let args = ["api", path, "--jq", jq];
    let out = child::cli("gh", OsStr::new("gh"), &args, GH_TIMEOUT, "")?;
    serde_json::from_str(&out).map_err(|e| format!("gh api {path}: {e}"))
}

pub fn message(e: CliError) -> String {
    ErrorBody::from_cli(&e).message
}
