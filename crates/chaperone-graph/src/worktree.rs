//! The base branch's profile, read from git: what `check run tests` and
//! `smoke`, `pr open` and the diff check keep to. Never the worktree's copy.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use chaperone_core::git::{BASES, Failure, base_commit, git};
use chaperone_core::risk::Tier;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The repo's own profile: TOML, read from its base branch's remote ref and
/// never from the worktree, so an edit in a lane's change is not used. The
/// ref lives in the lane's clone, so this is a speed bump, not a guarantee.
pub const REPO_PROFILE: &str = ".chaperone/profile.toml";
/// A profile past this is refused, not cut.
const PROFILE_BYTES: usize = 1024 * 1024;
/// The repo's notes to its reviewers, Markdown, read from the base branch
/// as the profile is.
pub const REVIEW_NOTES: &str = "REVIEW.md";
/// Notes past this are refused, not cut: every lens's prompt carries them.
const NOTES_BYTES: usize = 16 * 1024;

/// Why a profile read gave no answer: the caller's input (the CLI's
/// `invalid_input`), or this side's failure (`internal`).
#[derive(Debug)]
pub enum Error {
    Invalid(String),
    Internal(String),
}

/// The profile's `[tests]` or `[smoke]`: what `chaperone check run tests`
/// or `smoke` runs.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tests {
    /// Run in order, each an argv: no shell reads it.
    pub commands: Vec<Vec<String>>,
    /// `[tests]` only: one argv run in place of `commands`, given the merge base, the head and
    /// a file of the changed paths as `CHAPERONE_BASE`, `CHAPERONE_HEAD` and `CHAPERONE_CHANGED`.
    pub changed: Option<Vec<String>>,
    /// The variable (`CARGO_TARGET_DIR`) the harness points at the lane's
    /// own build directory outside the checkout, kept between runs for speed.
    /// Never shared: another lane's build would replace the binaries its tests run (#157).
    pub target_dir: Option<String>,
    /// For the checkout and every command together, 1 to 86400 (default
    /// 1800).
    pub timeout_secs: Option<u64>,
}

/// `[rerun]`, a table of its own as `[size]` is: how the failed tests of one
/// `[tests]` command run once more by themselves.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rerun {
    /// Starts with the argv of the command it reruns; each failed test's
    /// name is added as an argument of its own. That command must run every test
    /// whatever fails (`--no-fail-fast`): only the tests it named run again (#651).
    pub command: Vec<String>,
    /// How a failed test's line reads: `*` is any text, `{name}` the name.
    pub failed: String,
}

impl Rerun {
    /// Each `*` takes as little as it can.
    pub fn name<'a>(&self, line: &'a str) -> Option<&'a str> {
        let (before, after) = self.failed.split_once("{name}")?;
        let mut parts = before.split('*');
        let mut rest = line.trim().strip_prefix(parts.next()?)?;
        for part in parts {
            rest = &rest[rest.find(part)? + part.len()..];
        }
        let name = match after {
            "" => rest,
            _ => rest.split_once(after)?.0,
        };
        Some(name.trim()).filter(|n| !n.is_empty())
    }
}

/// The `[tests]` or `[smoke]` of a base branch's profile, the sha256 of the profile's
/// text, and the base and the commit it was read at.
#[derive(Debug)]
pub struct BaseTests {
    pub tests: Tests,
    pub rerun: Option<Rerun>,
    pub hash: String,
    pub base: &'static str,
    pub commit: String,
}

/// The `[<table>]` (`tests` or `smoke`) of the base branch's
/// [`REPO_PROFILE`] for the repo `dir` is in, never the worktree's copy.
/// No profile, no such table, no command, a timeout out of range or a
/// `target_dir` that is no plain variable name (or is `PATH` or `HOME`)
/// refuses, so "not run" never reads as a pass.
pub fn commands_in(
    bin: &Path,
    dir: &Path,
    table: &str,
    deadline: Instant,
) -> Result<BaseTests, Error> {
    let Some(found) = base_profile(bin, dir, deadline)? else {
        return Err(Error::Invalid(format!(
            "no {REPO_PROFILE} on the base branch ({})",
            BASES.join(", ")
        )));
    };
    let at = found.at();
    let bad = |why: &str| Err(Error::Invalid(format!("profile {at}: {why}")));
    let mut profile: toml::Table = match toml::from_str(&found.text) {
        Ok(p) => p,
        Err(e) => return bad(e.message()),
    };
    let tests = profile.remove(table).map(toml::Value::try_into::<Tests>);
    let tests = match tests.transpose() {
        Ok(t) => t,
        Err(e) => return bad(e.message()),
    };
    let Some(tests) =
        tests.filter(|t| !t.commands.is_empty() && t.commands.iter().all(|c| !c.is_empty()))
    else {
        return bad(&format!("no [{table}] commands (each a non-empty argv)"));
    };
    if tests
        .timeout_secs
        .is_some_and(|t| !(1..=86_400).contains(&t))
    {
        return bad(&format!("[{table}] timeout_secs must be 1 to 86400"));
    }
    match &tests.changed {
        Some(_) if table != "tests" => return bad(&format!("[{table}] has no changed")),
        Some(c) if c.is_empty() => return bad("[tests] changed must be a non-empty argv"),
        _ => {}
    }
    let name = |v: &str| {
        v.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
            && v.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            && !matches!(v, "PATH" | "HOME")
    };
    if tests.target_dir.as_deref().is_some_and(|v| !name(v)) {
        return bad(&format!(
            "[{table}] target_dir must be a variable name, [A-Z_][A-Z0-9_]*, not PATH or HOME"
        ));
    }
    let rerun = (table == "tests")
        .then(|| profile.remove("rerun"))
        .flatten();
    let rerun: Option<Rerun> = match rerun.map(toml::Value::try_into).transpose() {
        Ok(r) => r,
        Err(e) => return bad(&format!("[rerun] {}", e.message())),
    };
    if let Some(r) = &rerun {
        let mut commands = tests.commands.iter().chain(&tests.changed);
        if !commands.any(|c| r.command.starts_with(c)) {
            return bad("[rerun] command must start with one of the [tests] commands");
        }
        if !r.failed.contains("{name}") {
            return bad("[rerun] failed must have a {name}");
        }
    }
    Ok(BaseTests {
        tests,
        rerun,
        hash: format!("{:x}", Sha256::digest(&found.text)),
        base: found.base,
        commit: found.commit,
    })
}

/// Never the worktree's copy, so a PR cannot change its own profile.
pub fn profile_text(bin: &Path, dir: &Path, deadline: Instant) -> Result<Option<String>, Error> {
    Ok(base_profile(bin, dir, deadline)?.map(|found| found.text))
}

/// Whether the base branch's [`REPO_PROFILE`] for the repo `dir` is in has
/// a `[<table>]`, whatever it holds: a declared table that does not load
/// still counts, so a check that needs its result fails closed. No profile
/// declares none.
pub fn declares(bin: &Path, dir: &Path, table: &str, deadline: Instant) -> Result<bool, Error> {
    let Some(found) = base_profile(bin, dir, deadline)? else {
        return Ok(false);
    };
    match toml::from_str::<toml::Table>(&found.text) {
        Ok(profile) => Ok(profile.contains_key(table)),
        Err(e) => Err(Error::Invalid(format!(
            "profile {}: {}",
            found.at(),
            e.message()
        ))),
    }
}

/// `[lanes] cleanup` of the base branch's [`REPO_PROFILE`], true when unset.
pub fn cleans_up(bin: &Path, dir: &Path, deadline: Instant) -> Result<bool, Error> {
    let Some(found) = base_profile(bin, dir, deadline)? else {
        return Ok(true);
    };
    let bad = |why: &str| Error::Invalid(format!("profile {}: {why}", found.at()));
    let profile: toml::Table = toml::from_str(&found.text).map_err(|e| bad(e.message()))?;
    match profile.get("lanes").and_then(|lanes| lanes.get("cleanup")) {
        None => Ok(true),
        Some(toml::Value::Boolean(on)) => Ok(*on),
        Some(_) => Err(bad("[lanes] cleanup must be true or false")),
    }
}

/// What a lane's Claude session keeps of the user's own set-up.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClaudeTools {
    pub mcp_servers: Vec<String>,
    /// `<plugin>@<marketplace>`.
    pub plugins: Vec<String>,
    /// By folder name; a claude.ai one is `anthropic-skills:<name>` (#641).
    pub skills: Vec<String>,
    pub bundled_skills: bool,
}

impl ClaudeTools {
    pub fn add(&mut self, more: ClaudeTools) {
        self.mcp_servers.extend(more.mcp_servers);
        self.plugins.extend(more.plugins);
        self.skills.extend(more.skills);
        self.bundled_skills |= more.bundled_skills;
    }
}

pub fn claude_tools(bin: &Path, dir: &Path, deadline: Instant) -> Result<ClaudeTools, Error> {
    let Some(found) = base_profile(bin, dir, deadline)? else {
        return Ok(ClaudeTools::default());
    };
    let bad = |e: toml::de::Error| {
        Error::Invalid(format!("profile {}: [claude] {}", found.at(), e.message()))
    };
    let mut profile: toml::Table = toml::from_str(&found.text).map_err(bad)?;
    let tools = profile.remove("claude").map(toml::Value::try_into);
    Ok(tools.transpose().map_err(bad)?.unwrap_or_default())
}

/// The `[pr]` rules of a base branch's profile that `chaperone pr open`
/// keeps to. Its other keys (`flow`, `create`, `address`, `merge`,
/// `stack`) are accepted and not read.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrRules {
    /// The title template: `{type}` one of `types`, `{key}` the lane's
    /// tracker key, `{text}` the lane's words, the rest literal.
    pub title: Option<String>,
    pub types: Vec<String>,
    /// The body's first lines, `{key}` filled.
    pub head: Vec<String>,
    /// Set when the PR is first recorded.
    pub assignee: Option<String>,
    /// Requested at the lane's ready handoff, not by `pr open`: a request notifies them (#333).
    pub reviewers: Vec<String>,
}

impl PrRules {
    /// Whether `title` fills the template with `key`, one of `types` and a
    /// `{text}` that is not empty and has no space at either end. With no
    /// template, any title fits.
    pub fn fits(&self, title: &str, key: &str) -> bool {
        let Some(template) = &self.title else {
            return true;
        };
        let Some((pre, post)) = template.split_once("{text}") else {
            return false;
        };
        let none = [String::new()];
        let types = match template.contains("{type}") {
            true => &self.types[..],
            false => &none[..],
        };
        let fill = |s: &str, t: &str| s.replace("{type}", t).replace("{key}", key);
        types.iter().any(|t| {
            let text = title.strip_prefix(&fill(pre, t));
            let text = text.and_then(|r| r.strip_suffix(&fill(post, t)));
            text.is_some_and(|text| !text.is_empty() && text.trim() == text)
        })
    }

    /// The `head` lines with `{key}` filled, then a blank line; empty when
    /// there are none.
    pub fn head(&self, key: &str) -> String {
        let head: String = self
            .head
            .iter()
            .map(|l| l.replace("{key}", key) + "\n")
            .collect();
        if head.is_empty() { head } else { head + "\n" }
    }
}

/// The [`PrRules`] of the base branch's [`REPO_PROFILE`] for the repo `dir`
/// is in, never the worktree's copy; none when there is no profile or no
/// `[pr]`. A profile that is not TOML, a `[pr]` that does not load, or a
/// `title` without exactly one `{text}`, with a second `{type}` or `{key}`,
/// another brace, or `{type}` and no `types` refuses.
pub fn pr_rules(bin: &Path, dir: &Path, deadline: Instant) -> Result<PrRules, Error> {
    let Some(found) = base_profile(bin, dir, deadline)? else {
        return Ok(PrRules::default());
    };
    let bad = |why: &str| Error::Invalid(format!("profile {}: {why}", found.at()));
    let mut profile: toml::Table = toml::from_str(&found.text).map_err(|e| bad(e.message()))?;
    let Some(pr) = profile.remove("pr") else {
        return Ok(PrRules::default());
    };
    let mut pr: toml::Table = pr.try_into().map_err(|e| bad(e.message()))?;
    for key in ["flow", "create", "address", "merge", "stack"] {
        pr.remove(key);
    }
    let rules: PrRules = toml::Value::Table(pr)
        .try_into()
        .map_err(|e| bad(e.message()))?;
    if let Some(t) = &rules.title {
        let rest = t.replacen("{text}", "", 1).replacen("{type}", "", 1);
        if t.matches("{text}").count() != 1
            || rest.replacen("{key}", "", 1).contains(['{', '}'])
            || (t.contains("{type}") && rules.types.is_empty())
        {
            return Err(bad(&format!(
                "[pr] title {t:?} needs one {{text}}, at most one {{type}} and one {{key}}, no \
                 other brace, and `types` when it names {{type}}"
            )));
        }
    }
    Ok(rules)
}

/// `[cases]`: the states and inputs the plan check asks every plan about.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cases {
    catalogue: Vec<String>,
}

/// The `[cases] catalogue` of the base branch's [`REPO_PROFILE`] for the
/// repo `dir` is in, never the worktree's copy; with no profile or no
/// `[cases]` there, that of `user`, the owner's own file as its path and
/// text; empty when neither has one. A profile that is not TOML or a
/// `[cases]` that does not load refuses, in `user` also when the repo's is
/// the one used. Only `check run plan` reads it, so a bad one refuses
/// nothing else.
pub fn case_catalogue(
    bin: &Path,
    dir: &Path,
    user: Option<(&Path, &str)>,
    deadline: Instant,
) -> Result<Vec<String>, Error> {
    let user = user.map(|(at, text)| cases_in(&at.display().to_string(), text));
    let user = user.transpose()?.flatten();
    let repo = base_profile(bin, dir, deadline)?.map(|found| cases_in(&found.at(), &found.text));
    let repo = repo.transpose()?.flatten();
    Ok(repo.or(user).map_or_else(Vec::new, |c| c.catalogue))
}

/// The `[cases]` of the profile `text` read at `at`; none when it has none.
fn cases_in(at: &str, text: &str) -> Result<Option<Cases>, Error> {
    let bad = |table: &str, e: toml::de::Error| {
        Error::Invalid(format!("profile {at}: {table}{}", e.message()))
    };
    let mut profile: toml::Table = toml::from_str(text).map_err(|e| bad("", e))?;
    let cases = profile.remove("cases").map(toml::Value::try_into::<Cases>);
    cases.transpose().map_err(|e| bad("[cases] ", e))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Diff {
    code: Vec<String>,
    #[serde(default)]
    not_code: Vec<String>,
}

/// `[size]`, its own table so a binary that predates it still loads the
/// profile: the globs of test files, whose lines the size cap leaves out.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Size {
    tests: Vec<String>,
}

/// `[assets]`, a table of its own as `[size]` is: the globs of asset files,
/// those with no line counts that a size gate does not refuse.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assets {
    globs: Vec<String>,
}

/// `[test_changes]`, a table of its own as `[size]` is: the globs of
/// snapshot files, beside the harness's own defaults.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestChanges {
    snapshots: Vec<String>,
}

/// `[risk]`, a table of its own as `[size]` is: the globs of low and high
/// risk files, and the highest tier an orchestrator acts on.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RiskRules {
    pub low: Vec<String>,
    pub high: Vec<String>,
    pub orchestrator: Tier,
}

impl Default for RiskRules {
    fn default() -> Self {
        RiskRules {
            low: Vec::new(),
            high: Vec::new(),
            orchestrator: Tier::Low,
        }
    }
}

/// A `[[companions]]` rule (its own table, so a binary that predates it
/// still loads `[diff]`): a diff that changes a file `when` names
/// must change one `needs` names too.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Companion {
    pub name: String,
    pub when: Vec<String>,
    pub needs: Vec<String>,
}

/// A `[[review.required]]` lens: a review of a change to a file `when`
/// names is not complete until a lens has asked `prompt` of it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Required {
    pub name: String,
    pub when: Vec<String>,
    pub prompt: String,
}

/// A `[[deploy]]` rule: what a merge that changes a file `when` names
/// waits for or is followed by.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deploy {
    pub when: Vec<String>,
    pub order: String,
}

/// The `[diff] code` globs of a base branch's profile (a file matching one
/// is code even under docs or in Markdown) and its companion rules, with
/// the profile's hash, base and commit as [`BaseTests`] has them.
#[derive(Debug)]
pub struct BaseCode {
    pub code: Vec<String>,
    /// `[diff] not_code`: files that are not code unless `code` names them.
    pub not_code: Vec<String>,
    /// `[size] tests`: code files counted as test lines.
    pub tests: Vec<String>,
    /// `[assets] globs`: binary files the size gate lets through.
    pub assets: Vec<String>,
    /// `[test_changes] snapshots`: files whose change is a test change.
    pub snapshots: Vec<String>,
    pub risk: RiskRules,
    pub companions: Vec<Companion>,
    /// `[[review.required]]`: the lenses a review of the files they name needs.
    pub required: Vec<Required>,
    pub deploy: Vec<Deploy>,
    /// `[review] test_bar`: the tests a change must bring, in the owner's
    /// words, which a lean review is shown.
    pub test_bar: Option<String>,
    /// Absent, the machine's `CHAPERONE_EXTRA_REVIEWERS` decides; with neither, none: the change
    /// and what it is for go to the model of each tool listed (#585).
    pub extra: Option<Vec<String>>,
    pub hash: String,
    pub base: &'static str,
    pub commit: String,
}

/// No `[diff]` names no globs.
pub fn code_globs(bin: &Path, dir: &Path, deadline: Instant) -> Result<Option<BaseCode>, Error> {
    let Some(found) = base_profile(bin, dir, deadline)? else {
        return Ok(None);
    };
    let bad =
        |e: toml::de::Error| Error::Invalid(format!("profile {}: {}", found.at(), e.message()));
    let mut profile: toml::Table = toml::from_str(&found.text).map_err(bad)?;
    let diff = profile.remove("diff").map(toml::Value::try_into::<Diff>);
    let (code, not_code) = diff
        .transpose()
        .map_err(bad)?
        .map_or_else(Default::default, |d| (d.code, d.not_code));
    let size = profile.remove("size").map(toml::Value::try_into::<Size>);
    let tests = size
        .transpose()
        .map_err(bad)?
        .map_or_else(Vec::new, |s| s.tests);
    let assets = profile
        .remove("assets")
        .map(toml::Value::try_into::<Assets>);
    let assets = assets
        .transpose()
        .map_err(bad)?
        .map_or_else(Vec::new, |a| a.globs);
    let changes = profile
        .remove("test_changes")
        .map(toml::Value::try_into::<TestChanges>);
    let snapshots = changes
        .transpose()
        .map_err(bad)?
        .map_or_else(Vec::new, |t| t.snapshots);
    let risk = profile
        .remove("risk")
        .map(toml::Value::try_into::<RiskRules>);
    let risk = risk.transpose().map_err(bad)?.unwrap_or_default();
    if risk.orchestrator == Tier::High {
        return Err(Error::Invalid(format!(
            "profile {}: [risk] orchestrator is none, low or medium: high is always the owner's",
            found.at()
        )));
    }
    let rules = profile
        .remove("companions")
        .map(toml::Value::try_into::<Vec<Companion>>);
    let companions = rules.transpose().map_err(bad)?.unwrap_or_default();
    let named = |n: &str| !n.is_empty() && !n.contains(|c: char| c.is_whitespace() || c == ':');
    if let Some(c) = companions
        .iter()
        .find(|c| !named(&c.name) || c.when.is_empty() || c.needs.is_empty())
    {
        return Err(Error::Invalid(format!(
            "profile {}: [[companions]] {:?} needs a name without spaces or `:`, and \
             non-empty `when` and `needs`",
            found.at(),
            c.name
        )));
    }
    let deploy = profile
        .remove("deploy")
        .map(toml::Value::try_into::<Vec<Deploy>>);
    let deploy = deploy.transpose().map_err(bad)?.unwrap_or_default();
    let line = |t: &str| !t.trim().is_empty() && !t.contains(char::is_control);
    if deploy.iter().any(|d| d.when.is_empty() || !line(&d.order)) {
        return Err(Error::Invalid(format!(
            "profile {}: each [[deploy]] needs a non-empty `when` and an `order` of one line",
            found.at()
        )));
    }
    let test_bar = match profile.get("review").and_then(|r| r.get("test_bar")) {
        None => None,
        Some(toml::Value::String(bar)) => Some(bar.clone()),
        Some(_) => {
            let at = found.at();
            return Err(Error::Invalid(format!(
                "profile {at}: [review] test_bar is not text"
            )));
        }
    };
    let extra = profile.get("review").and_then(|r| r.get("extra")).cloned();
    let extra = extra.map(toml::Value::try_into::<Vec<String>>);
    let extra = extra.transpose().map_err(bad)?;
    let required = profile
        .get("review")
        .and_then(|r| r.get("required"))
        .cloned();
    let required = required.map(toml::Value::try_into::<Vec<Required>>);
    let required = required.transpose().map_err(bad)?.unwrap_or_default();
    if let Some(r) = required
        .iter()
        .find(|r| !named(&r.name) || r.when.is_empty() || r.prompt.trim().is_empty())
    {
        return Err(Error::Invalid(format!(
            "profile {}: [[review.required]] {:?} needs a name without spaces or `:`, a \
             non-empty `when` and a prompt",
            found.at(),
            r.name
        )));
    }
    Ok(Some(BaseCode {
        code,
        not_code,
        tests,
        assets,
        snapshots,
        risk,
        companions,
        required,
        deploy,
        test_bar,
        extra,
        hash: format!("{:x}", Sha256::digest(&found.text)),
        base: found.base,
        commit: found.commit,
    }))
}

/// A profile as a base branch holds it: the base, the commit it pointed
/// at and the text.
struct BaseProfile {
    base: &'static str,
    commit: String,
    text: String,
}

impl BaseProfile {
    fn at(&self) -> String {
        format!("{}:{REPO_PROFILE}", self.base)
    }
}

/// A base branch's [`REVIEW_NOTES`]: the whole file, and from its optional
/// TOML front matter between `+++` lines the globs of the files a review
/// does not read and the nits it keeps.
#[derive(Debug)]
pub struct ReviewNotes {
    pub text: String,
    pub skip: Vec<String>,
    pub max_nits: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Front {
    #[serde(default)]
    skip: Vec<String>,
    max_nits: Option<usize>,
}

/// The [`ReviewNotes`] of the base branch for the repo `dir` is in; None
/// when it has none. A link or no file, past [`NOTES_BYTES`], or front
/// matter that is not closed or does not load refuses by name.
pub fn review_notes(
    bin: &Path,
    dir: &Path,
    deadline: Instant,
) -> Result<Option<ReviewNotes>, Error> {
    let Some(found) = base_file(bin, dir, deadline, REVIEW_NOTES, NOTES_BYTES)? else {
        return Ok(None);
    };
    let at = format!("{}:{REVIEW_NOTES}", found.base);
    let front = match found.text.strip_prefix("+++\n") {
        None => String::new(),
        Some(rest) => {
            let Some(n) = rest.lines().position(|l| l == "+++") else {
                return Err(Error::Invalid(format!(
                    "{at}: front matter has no closing +++"
                )));
            };
            rest.lines().take(n).collect::<Vec<_>>().join("\n")
        }
    };
    let front: Front =
        toml::from_str(&front).map_err(|e| Error::Invalid(format!("{at}: {}", e.message())))?;
    Ok(Some(ReviewNotes {
        text: found.text,
        skip: front.skip,
        max_nits: front.max_nits,
    }))
}

/// [`REPO_PROFILE`] at the commit the first of [`BASES`] this clone has
/// points at, or the commit [`chaperone_core::git::pin`] gave it; None
/// when there is no base or it has no such file. The bases are read as remote refs by their full names, so a local branch
/// called `origin/main` is not one, and what the worktree or the index
/// holds at the path changes nothing.
fn base_profile(bin: &Path, dir: &Path, deadline: Instant) -> Result<Option<BaseProfile>, Error> {
    base_file(bin, dir, deadline, REPO_PROFILE, PROFILE_BYTES)
}

thread_local! {
    /// What [`base_file`] read, by commit and path: a commit's files never change.
    static READ: RefCell<HashMap<(String, String), String>> = RefCell::default();
}

/// `path` as [`base_profile`] reads the profile, refused past `limit` bytes.
fn base_file(
    bin: &Path,
    dir: &Path,
    deadline: Instant,
    path: &str,
    limit: usize,
) -> Result<Option<BaseProfile>, Error> {
    let failed = |name: &str, e: Failure| match e {
        Failure::TimedOut => Error::Internal(format!("git {name}: timed out")),
        Failure::BadRevision => Error::Invalid(format!("git {name}: a commit this clone lacks")),
        Failure::Other(e) => Error::Invalid(e),
    };
    let call = |args: &[&str]| match git(bin, dir, args, deadline, limit) {
        Ok((out, false)) => Ok(String::from_utf8_lossy(&out).into_owned()),
        Ok((_, true)) => Err(Error::Invalid(format!(
            "{path}: git {} output past {limit} bytes",
            args[0]
        ))),
        Err(e) => Err(failed(args[0], e)),
    };
    // The commit is read once and used below, so the profile is the one at
    // the commit recorded even if the ref moves meanwhile.
    let found = base_commit(bin, dir, deadline).map_err(|e| failed("for-each-ref", e))?;
    let Some((base, commit)) = found else {
        return Ok(None);
    };
    let key = (commit.clone(), path.to_string());
    if let Some(text) = READ.with_borrow(|read| read.get(&key).cloned()) {
        return Ok(Some(BaseProfile { base, commit, text }));
    }
    // `<mode> <type> <id>\t<path>\0`, or nothing when the base has none.
    let tree = call(&["ls-tree", "-z", &commit, "--", path])?;
    let mut cols = tree.split([' ', '\t']);
    let (mode, kind, id) = (cols.next(), cols.next(), cols.next());
    let Some(id) = id else {
        return Ok(None);
    };
    if kind != Some("blob") || mode == Some("120000") {
        let named = if path == REPO_PROFILE { "profile " } else { "" };
        return Err(Error::Invalid(format!("{named}{base}:{path}: not a file")));
    }
    let text = call(&["cat-file", "blob", id])?;
    READ.with_borrow_mut(|read| read.insert(key, text.clone()));
    Ok(Some(BaseProfile { base, commit, text }))
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::Duration;

    use super::*;

    const PROFILE: &str = "[tests]\ncommands = [[\"command\"]]\n";

    /// The lines nextest, vitest, pytest and cargo print for a failed test.
    #[test]
    fn a_failed_line_gives_its_name() {
        let nextest = "* [*] (*) * {name}";
        for (failed, line, name) in [
            (
                nextest,
                "        FAIL [   0.006s] (2/4) a::it b::adds",
                Some("b::adds"),
            ),
            (
                nextest,
                "     SIGABRT [   1.1s] ( 4/40) a adds",
                Some("adds"),
            ),
            (nextest, "error: test run failed", None),
            (
                "FAIL {name}",
                " FAIL  src/a.test.ts > sums > adds one",
                Some("src/a.test.ts > sums > adds one"),
            ),
            (
                "FAILED {name} - ",
                "FAILED t/a.py::adds - AssertionError",
                Some("t/a.py::adds"),
            ),
            (
                "test {name} ... FAILED",
                "test b::adds ... FAILED",
                Some("b::adds"),
            ),
            ("test {name} ... FAILED", "test b::adds ... ok", None),
            ("FAIL {name}", "FAIL ", None),
        ] {
            let rerun = Rerun {
                command: Vec::new(),
                failed: failed.into(),
            };
            assert_eq!(rerun.name(line), name, "{failed}: {line}");
        }
    }

    /// The repo's profile is its base branch's: an edit in the worktree or
    /// a later commit does not change it, and a broken one or a link
    /// refuses by name.
    #[test]
    fn profile_comes_from_the_base_branch() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        let commit = |text: &str| {
            std::fs::create_dir_all(wt.join(".chaperone")).unwrap();
            std::fs::write(wt.join(REPO_PROFILE), text).unwrap();
            run(&["add", "-A"]);
            run(&["commit", "-q", "-m", "profile"]);
        };
        let rules = || {
            let deadline = Instant::now() + Duration::from_secs(5);
            commands_in(Path::new("git"), wt, "tests", deadline)
        };
        let kinds = |r: BaseTests| r.tests.commands[0].clone();
        run(&["init", "-q"]);
        run(&["commit", "-q", "--allow-empty", "-m", "one"]);
        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        // The lane adds a profile, and a local branch takes the base's
        // name: the base has none.
        commit(PROFILE);
        run(&["branch", "origin/main"]);
        let Err(Error::Invalid(why)) = rules() else {
            panic!("a profile the base does not have was read");
        };
        assert!(why.starts_with("no .chaperone/profile.toml"), "{why}");

        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        // The lane rewrites its rules, committed and not: the base's hold.
        commit(&PROFILE.replace("command", "weakened"));
        std::fs::write(wt.join(REPO_PROFILE), "not toml").unwrap();
        assert_eq!(kinds(rules().unwrap()), ["command"]);

        commit("[areas]\n");
        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let Err(Error::Invalid(why)) = rules() else {
            panic!("a profile with no [tests] answered");
        };
        let named = "profile origin/main:.chaperone/profile.toml: no [tests] commands (each a non-empty argv)";
        assert_eq!(why, named);

        commit("[smoke]\ncommands = [[\"x\"]]\nchanged = [\"y\"]\n");
        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let deadline = Instant::now() + Duration::from_secs(5);
        let Err(Error::Invalid(why)) = commands_in(Path::new("git"), wt, "smoke", deadline) else {
            panic!("a [smoke] changed loaded");
        };
        assert!(why.ends_with("[smoke] has no changed"), "{why}");

        for (rerun, named) in [
            (
                "command = [\"t\"]\nfailed = \"{name}\"",
                "must start with one",
            ),
            (
                "command = [\"command\"]\nfailed = \"FAIL\"",
                "must have a {name}",
            ),
            ("command = [\"command\"]", "[rerun] missing field `failed`"),
        ] {
            commit(&format!("{PROFILE}[rerun]\n{rerun}\n"));
            run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            let Err(Error::Invalid(why)) = rules() else {
                panic!("loaded: {rerun}");
            };
            assert!(why.contains(named), "{why}");
        }

        // A link is not followed: its target would be the lane's to choose.
        std::fs::remove_file(wt.join(REPO_PROFILE)).unwrap();
        std::os::unix::fs::symlink("elsewhere.toml", wt.join(REPO_PROFILE)).unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "link"]);
        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let Err(Error::Invalid(why)) = rules() else {
            panic!("a link answered");
        };
        assert_eq!(
            why,
            "profile origin/main:.chaperone/profile.toml: not a file"
        );
    }
    /// REVIEW.md is read from the base branch; front matter that does not
    /// load refuses by name.
    #[test]
    fn review_notes_come_from_the_base_and_refuse_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        let run = |args: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(wt);
            cmd.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
            assert!(
                cmd.args(args).output().unwrap().status.success(),
                "git {args:?}"
            );
        };
        let base = |text: &str| {
            std::fs::write(wt.join(REVIEW_NOTES), text).unwrap();
            run(&["add", "-A"]);
            run(&["commit", "-q", "--allow-empty", "-m", "notes"]);
            run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            let deadline = Instant::now() + Duration::from_secs(5);
            review_notes(Path::new("git"), wt, deadline)
        };
        run(&["init", "-q"]);
        let notes = base("+++\nskip = [\"docs/**\"]\nmax_nits = 2\n+++\nIt loses data.\n").unwrap();
        let notes = notes.unwrap();
        assert_eq!(
            (notes.skip, notes.max_nits),
            (vec!["docs/**".into()], Some(2))
        );
        assert!(base("Only prose.\n").unwrap().unwrap().skip.is_empty());
        for (text, why) in [
            ("+++\nskip = [\"a\"]\n", "front matter has no closing +++"),
            ("+++\nmax_nit = 1\n+++\n", "unknown field `max_nit`"),
            ("+++\nmax_nits = -1\n+++\n", "expected usize"),
        ] {
            let Err(Error::Invalid(e)) = base(text) else {
                panic!("{text:?} loaded");
            };
            assert!(
                e.starts_with("origin/main:REVIEW.md: ") && e.contains(why),
                "{e}"
            );
        }
    }
}
