//! The base branch's profile, read from git, never the worktree's copy: a PR
//! cannot change the rules that check it.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Instant;

use chaperone_core::git::{BASES, Failure, base_commit, git};
use chaperone_core::review::{RULES_BYTES, RuleFile};
use chaperone_core::risk::Tier;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::executable;
use crate::entry::glob;

/// The ref lives in the lane's clone, so this is a speed bump, not a guarantee.
pub const REPO_PROFILE: &str = ".chaperone/profile.toml";
const PROFILE_BYTES: usize = 1024 * 1024;
pub const REVIEW_NOTES: &str = "REVIEW.md";
/// Notes past this are refused, not cut: every lens's prompt carries them.
const NOTES_BYTES: usize = 16 * 1024;

/// Invalid maps to the CLI's `invalid_input`; Internal maps to `internal`.
#[derive(Debug)]
pub enum Error {
    Invalid(String),
    Internal(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tests {
    /// Each argv runs with no shell reading it, on any machine.
    #[serde(default)]
    pub commands: Vec<Vec<String>>,
    /// Run after `commands` (or `changed`), each only on a machine that has what it needs.
    #[serde(default)]
    pub suites: Vec<Suite>,
    /// `[tests]` only: one argv run in place of `commands`, given the merge base, the head and
    /// a file of the changed paths as `CHAPERONE_BASE`, `CHAPERONE_HEAD` and `CHAPERONE_CHANGED`.
    pub changed: Option<Vec<String>>,
    /// The variable (`CARGO_TARGET_DIR`) the harness points at the lane's
    /// own build directory outside the checkout.
    /// Never shared: another lane's build would replace the binaries its tests run (#157).
    pub target_dir: Option<String>,
    /// For the checkout and every command together (default 1800).
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub name: String,
    #[serde(default)]
    pub needs: Needs,
    pub commands: Vec<Vec<String>>,
}

/// The system this machine runs, `linux` or `macos`. Only a debug build takes another for a test.
pub fn system() -> String {
    let test = cfg!(debug_assertions).then(|| std::env::var("CHAPERONE_TEST_SYSTEM").ok());
    test.flatten()
        .unwrap_or_else(|| std::env::consts::OS.into())
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Needs {
    pub system: System,
    /// Each looked up on PATH.
    pub tools: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum System {
    #[default]
    Any,
    Linux,
    Macos,
}

impl Needs {
    /// Why this machine cannot run it.
    pub fn lacks(&self) -> Option<String> {
        let here = system();
        let system = match self.system {
            System::Any => &here,
            System::Linux => "linux",
            System::Macos => "macos",
        };
        let other = (system != here).then(|| format!("needs {system}, this machine is {here}"));
        let tools = self.tools.iter().filter(|t| !executable(Path::new(""), t));
        let tools = tools.map(|t| format!("needs {t}, not on this machine's PATH"));
        let why: Vec<_> = other.into_iter().chain(tools).collect();
        (!why.is_empty()).then(|| why.join("; "))
    }
}

impl Tests {
    /// The commands of the suites this machine can run, and `{name, why, needs}` of each it cannot.
    pub fn suites_here(&self) -> (Vec<Vec<String>>, Vec<Value>) {
        let (mut commands, mut not_run) = (Vec::new(), Vec::new());
        for suite in &self.suites {
            match suite.needs.lacks() {
                None => commands.extend(suite.commands.iter().cloned()),
                Some(why) => {
                    not_run.push(json!({"name": suite.name, "why": why, "needs": suite.needs}))
                }
            }
        }
        (commands, not_run)
    }
}

/// Its own table, so a binary that predates it still loads the profile.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rerun {
    /// Each failed test's name is added as an argument of its own. The command it reruns must run
    /// every test whatever fails (`--no-fail-fast`): only the tests it named run again (#651).
    pub command: Vec<String>,
    /// How a failed test's line reads: `*` is any text, `{name}` the name.
    pub failed: String,
}

impl Rerun {
    pub fn name<'a>(&self, line: &'a str) -> Option<&'a str> {
        failed_name(&self.failed, line)
    }
}

pub fn failed_name<'a>(failed: &str, line: &'a str) -> Option<&'a str> {
    let (before, after) = failed.split_once("{name}")?;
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

/// What the PR's CI may fail on through no fault of the change.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Flakes {
    /// Names of checks, as GitHub lists them.
    pub jobs: Vec<String>,
    pub tests: Vec<String>,
    /// How the line of every failed test, and of no other, reads in a job's log, as `[rerun] failed`.
    pub failed: String,
}

pub fn flakes(bin: &Path, dir: &Path, deadline: Instant) -> Result<Flakes, Error> {
    let Some(found) = base_profile(bin, dir, deadline)? else {
        return Ok(Flakes::default());
    };
    let bad = |why: &str| Error::Invalid(format!("profile {}: {why}", found.at()));
    let mut profile: toml::Table = toml::from_str(&found.text).map_err(|e| bad(e.message()))?;
    let flakes = profile.remove("flakes").map(toml::Value::try_into);
    let flakes: Flakes = (flakes.transpose())
        .map_err(|e| bad(&format!("[flakes] {}", e.message())))?
        .unwrap_or_default();
    if !flakes.tests.is_empty() && !flakes.failed.contains("{name}") {
        return Err(bad("[flakes] tests need a failed with a {name}"));
    }
    Ok(flakes)
}

#[derive(Debug)]
pub struct BaseTests {
    pub tests: Tests,
    pub rerun: Option<Rerun>,
    pub hash: String,
    pub base: &'static str,
    pub commit: String,
}

/// Never the worktree's copy; refuses on any missing or bad part, so 'not run'
/// never reads as a pass.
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
    let Some(tests) = tests.filter(|t| {
        (!t.commands.is_empty() || !t.suites.is_empty() && t.changed.is_none())
            && t.commands.iter().all(|c| !c.is_empty())
    }) else {
        return bad(&format!("no [{table}] commands (each a non-empty argv)"));
    };
    for (i, suite) in tests.suites.iter().enumerate() {
        if tests.suites[..i].iter().any(|s| s.name == suite.name) {
            return bad(&format!(
                "two of [[{table}.suites]] are named {:?}",
                suite.name
            ));
        }
        let commands = &suite.commands;
        if suite.name.trim().is_empty() || commands.is_empty() || commands.iter().any(Vec::is_empty)
        {
            return bad(&format!(
                "each of [[{table}.suites]] needs a name and commands (each a non-empty argv)"
            ));
        }
        let mut tools = suite.needs.tools.iter();
        if let Some(tool) = tools.find(|t| t.is_empty() || t.contains('/')) {
            return bad(&format!(
                "[[{table}.suites]] {}: tool {tool:?} is not a name to look up on PATH",
                suite.name
            ));
        }
    }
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
        let suites = tests.suites.iter().flat_map(|s| &s.commands);
        let mut commands = tests.commands.iter().chain(&tests.changed).chain(suites);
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

/// A table that will not load still counts, so a check that needs it fails
/// closed.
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

pub fn outside_review(bin: &Path, dir: &Path, deadline: Instant) -> Result<bool, Error> {
    let Some(found) = base_profile(bin, dir, deadline)? else {
        return Ok(false);
    };
    let bad =
        |e: toml::de::Error| Error::Invalid(format!("profile {}: {}", found.at(), e.message()));
    let profile: toml::Table = toml::from_str(&found.text).map_err(bad)?;
    let daisy = profile.get("review").and_then(|r| r.get("daisy"));
    Ok(daisy.and_then(toml::Value::as_bool) == Some(true))
}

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

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrRules {
    /// A template: `{type}` is one of `types`, `{key}` the lane's tracker key, `{text}` the
    /// lane's words, the rest literal.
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

    pub fn head(&self, key: &str) -> String {
        let head: String = self
            .head
            .iter()
            .map(|l| l.replace("{key}", key) + "\n")
            .collect();
        if head.is_empty() { head } else { head + "\n" }
    }
}

/// Never the worktree's copy, so a PR cannot change its own rules.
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

/// Never the worktree's copy. Only `check run plan` reads it, so a bad one
/// refuses nothing else.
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

/// Its own table so a binary that predates it still loads the profile.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Size {
    tests: Vec<String>,
}

/// Files the size gate lets through without line counts; its own table, as
/// `[size]` is.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assets {
    globs: Vec<String>,
}

/// Snapshot globs, beside the harness's defaults; its own table for an older
/// binary.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestChanges {
    snapshots: Vec<String>,
}

/// Files a command writes, such as snapshots and lock files; its own table, as `[size]` is.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Generated {
    globs: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ci {
    tests: Vec<String>,
    #[serde(default)]
    config: Vec<String>,
}

/// Low and high risk file globs; its own table, as `[size]` is.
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

/// A file matching a `code` glob is code even under docs or in Markdown.
#[derive(Debug)]
pub struct BaseCode {
    pub code: Vec<String>,
    /// Not code, unless a `code` glob names it.
    pub not_code: Vec<String>,
    pub tests: Vec<String>,
    pub assets: Vec<String>,
    pub snapshots: Vec<String>,
    /// A merge of the base that conflicts only in these is not reviewed again (#716).
    pub generated: Vec<String>,
    /// Jobs that must pass where a merge of the base leaves the tests to CI (#653).
    pub ci_tests: Vec<String>,
    /// This machine is a Mac that runs a suite of `[tests]`, which those jobs do not (#728).
    pub mac_suite_here: bool,
    /// Paths beside `.github/` and `.config/` that decide what those jobs prove (#765).
    pub ci_config: Vec<String>,
    pub risk: RiskRules,
    pub companions: Vec<Companion>,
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

impl BaseCode {
    /// GitHub runs a PR's own workflows and test config: one that changes `path` could weaken the
    /// jobs of `ci_tests`.
    pub fn decides_ci(&self, path: &str) -> bool {
        matches!(path.split('/').next(), Some(".github" | ".config"))
            || self.ci_config.iter().any(|g| glob(g, path))
    }
}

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
    let generated = profile
        .remove("generated")
        .map(toml::Value::try_into::<Generated>);
    let generated = generated
        .transpose()
        .map_err(bad)?
        .map_or_else(Vec::new, |g| g.globs);
    let ci = profile.remove("ci").map(toml::Value::try_into::<Ci>);
    let ci = ci.transpose().map_err(bad)?;
    let blank = |list: &[String]| list.iter().any(|entry| entry.trim().is_empty());
    if (ci.as_ref()).is_some_and(|ci| ci.tests.is_empty() || blank(&ci.tests)) {
        return Err(Error::Invalid(format!(
            "profile {}: [ci] tests must name each CI job that runs the tests",
            found.at()
        )));
    }
    if ci.as_ref().is_some_and(|ci| blank(&ci.config)) {
        return Err(Error::Invalid(format!(
            "profile {}: [ci] config has a blank entry: each is a path glob",
            found.at()
        )));
    }
    let (ci_tests, ci_config) = ci.map_or_else(Default::default, |ci| (ci.tests, ci.config));
    let suites = profile.remove("tests").filter(|_| !ci_tests.is_empty());
    let suites = suites.map(toml::Value::try_into::<Tests>).transpose();
    let suites = suites.map_err(bad)?.map_or_else(Vec::new, |t| t.suites);
    let mac_suite_here = (suites.iter())
        .any(|s| matches!(s.needs.system, System::Macos) && s.needs.lacks().is_none());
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
        generated,
        ci_tests,
        mac_suite_here,
        ci_config,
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

/// Refuses by name, so a bad REVIEW.md never reads as none.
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

/// Remote refs by full name, so a local branch called origin/main is not one;
/// the worktree and index change nothing.
fn base_profile(bin: &Path, dir: &Path, deadline: Instant) -> Result<Option<BaseProfile>, Error> {
    base_file(bin, dir, deadline, REPO_PROFILE, PROFILE_BYTES)
}

thread_local! {
    /// What [`base_file`] read, by commit and path: a commit's files never change.
    static READ: RefCell<HashMap<(String, String), String>> = RefCell::default();
}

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

/// The folders of rule files that may name the paths they are for.
pub const RULE_DIRS: [&str; 3] = [".agents/rules", ".claude/rules", ".cursor/rules"];
const TREE_BYTES: usize = 1024 * 1024;

/// The base branch's rule files for the `changed` paths, the closest to the change first (by the
/// folders its own or its pattern names), and what a reader must know is not in them.
pub fn repo_rules(
    bin: &Path,
    dir: &Path,
    deadline: Instant,
    changed: &[&str],
) -> Result<(Vec<RuleFile>, Vec<String>), Error> {
    let failed = |e: Failure| match e {
        Failure::TimedOut => Error::Internal("the repo's rule files: git timed out".into()),
        Failure::BadRevision => {
            Error::Invalid("the repo's rule files: a commit this clone lacks".into())
        }
        Failure::Other(e) => Error::Invalid(format!("the repo's rule files: {e}")),
    };
    let Some((_, commit)) = base_commit(bin, dir, deadline).map_err(failed)? else {
        return Ok(Default::default());
    };
    let folders = changed
        .iter()
        .flat_map(|p| Path::new(p).ancestors().skip(1));
    let folders: BTreeSet<&Path> = folders.collect();
    let named = folders
        .iter()
        .flat_map(|f| ["AGENTS.md", "CLAUDE.md"].map(|n| f.join(n).display().to_string()));
    let named: BTreeSet<String> = named.collect();
    let list = |how: &str, paths: &[&str]| {
        let args = [
            "--literal-pathspecs",
            "ls-tree",
            how,
            "--long",
            &commit,
            "--",
        ];
        let args = [&args[..], paths].concat();
        match git(bin, dir, &args, deadline, TREE_BYTES).map_err(failed)? {
            (_, true) => Err(Error::Invalid(
                "the repo's rule files: too many to list".into(),
            )),
            (tree, false) => Ok(String::from_utf8_lossy(&tree).into_owned()),
        }
    };
    // Git lists nothing under a parent that is a link or a submodule.
    let parents = list("-z", &RULE_DIRS.map(|d| d.trim_end_matches("/rules")))?;
    let paths: Vec<&str> = named.iter().map(String::as_str).collect();
    let tree = list("-rz", &[&RULE_DIRS[..], &paths].concat())?;
    // `<mode> <type> <id> <size>\t<path>\0`
    let rows = |tree| str::split(tree, '\0').filter_map(|row| row.split_once('\t'));
    let (mut found, mut notes) = (Vec::new(), Vec::new());
    for (cols, path) in rows(&parents) {
        if cols.starts_with("120000") {
            notes.push(format!("`{path}`: a symlink, not followed"));
        }
    }
    for (cols, path) in rows(&parents).chain(rows(&tree)) {
        if cols.starts_with("160000") {
            notes.push(format!("`{path}`: a submodule, not followed"));
        }
    }
    let (mut rule_files, mut links) = (Vec::new(), Vec::new());
    for (cols, path) in rows(&tree) {
        let nested = named.contains(path);
        let cols: Vec<_> = cols.split_whitespace().collect();
        let [mode, "blob", id, bytes] = cols[..] else {
            continue;
        };
        let link = mode == "120000";
        if !link && !nested && !path.ends_with(".md") && !path.ends_with(".mdc") {
            continue;
        }
        let args = ["cat-file", "blob", id];
        let (text, _) = git(bin, dir, &args, deadline, RULES_BYTES + 1).map_err(failed)?;
        let text = String::from_utf8_lossy(&text).into_owned();
        if link {
            links.push((path, nested, target(path, &text)));
            continue;
        }
        if !nested {
            rule_files.push(path);
        }
        let closeness = match (nested, patterns(&text)) {
            (true, _) => path.matches('/').count(),
            (false, Some(globs)) if globs.is_empty() => 0,
            (false, Some(globs)) => {
                let hit = |g: &&String| changed.iter().any(|c| matches(g, c));
                let folders = |g: &String| g.split('*').next().map(|g| g.matches('/').count());
                match globs.iter().filter(hit).filter_map(folders).max() {
                    Some(folders) => folders,
                    None => continue,
                }
            }
            (false, None) => {
                notes.push(format!(
                    "`{path}`: the paths it is for could not be read, so it may not be for these \
                     files"
                ));
                0
            }
        };
        let bytes = bytes.parse().unwrap_or(text.len());
        let path = path.to_string();
        found.push((closeness, RuleFile { path, text, bytes }));
    }
    found.sort_by_key(|(closeness, _)| std::cmp::Reverse(*closeness));
    let found: Vec<RuleFile> = found.into_iter().map(|(_, file)| file).collect();
    for (path, nested, to) in links {
        // A rule file read under its own path was matched there; a folder's file applies here.
        let read = match nested {
            true => found.iter().any(|f| Some(&f.path) == to.as_ref()),
            false => to.is_some_and(|to| {
                RULE_DIRS.iter().any(|d| Path::new(&to).starts_with(d))
                    && rule_files.iter().any(|f| Path::new(f).starts_with(&to))
            }),
        };
        if !read {
            notes.push(format!("`{path}`: a symlink, not followed"));
        }
    }
    for RuleFile { path, text, .. } in found.iter().filter(|f| f.path.ends_with("CLAUDE.md")) {
        let imports = text.split_whitespace().filter_map(|w| w.strip_prefix('@'));
        for import in imports.filter(|i| i.contains(['.', '/'])) {
            let named = target(path, import);
            if !found.iter().any(|f| Some(&f.path) == named.as_ref()) {
                notes.push(format!("`{path}` imports `@{import}`, not followed"));
            }
        }
    }
    Ok((found, notes))
}

/// Why [`repo_rules`] gave `file` for the `changed` paths.
pub fn why(file: &RuleFile, changed: &[&str]) -> String {
    let path = Path::new(&file.path);
    if !RULE_DIRS.iter().any(|d| path.starts_with(d)) {
        return match path.parent().and_then(Path::to_str) {
            None | Some("") => "for the whole repo".into(),
            Some(folder) => format!("for all in `{folder}/`"),
        };
    }
    let globs = match patterns(&file.text) {
        None => return "the paths it is for could not be read".into(),
        Some(globs) => globs,
    };
    let hit = globs.iter().find_map(|g| {
        let on = changed.iter().find(|c| matches(g, c))?;
        Some(format!("its `{g}` matches `{on}`"))
    });
    hit.unwrap_or_else(|| "for every file".into())
}

/// The path that `to`, written in the file or link `from`, names; None outside the repo.
fn target(from: &str, to: &str) -> Option<String> {
    if to.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for part in to.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// A pattern with no `/` names a file in any folder.
fn matches(pattern: &str, path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    glob(pattern, path) || (!pattern.contains('/') && glob(pattern, name))
}

/// The `paths:` (Claude) or `globs:` (Cursor) of a rule file's header: empty when it is for every
/// file, None when they are not all patterns [`glob`] knows.
fn patterns(text: &str) -> Option<Vec<String>> {
    let text = text.replace("\r\n", "\n");
    let Some(rest) = text.strip_prefix("---\n") else {
        return Some(Vec::new());
    };
    let (header, _) = rest.split_once("\n---")?;
    if header.lines().any(|l| l.trim_end() == "alwaysApply: true") {
        return Some(Vec::new());
    }
    let mut lines = header.lines();
    let key = |l: &str| {
        let value = l.strip_prefix("paths:").or(l.strip_prefix("globs:"));
        value.map(|v| v.trim().to_string())
    };
    let Some(value) = lines.find_map(key) else {
        return Some(Vec::new());
    };
    let items: Vec<&str> = if value.is_empty() {
        let list = lines.map(str::trim);
        let list = list.take_while(|l| l.is_empty() || l.starts_with(['-', '#']));
        list.filter_map(|l| l.strip_prefix('-')).collect()
    } else if let Some(list) = value.strip_prefix('[') {
        list.strip_suffix(']')?.split(',').collect()
    } else {
        value.split(',').collect()
    };
    let items = items.iter().map(|i| i.trim().trim_matches(['"', '\'']));
    let items = items.map(|i| i.strip_prefix("./").unwrap_or(i));
    let items: Vec<_> = items.filter(|i| !i.is_empty()).map(String::from).collect();
    let known = |c: char| c.is_alphanumeric() || "*/._-()$@+~ ".contains(c);
    let plain = |i: &String| i.chars().all(known) && !i.starts_with('/') && !i.ends_with('/');
    items.iter().all(plain).then_some(items)
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::Duration;

    use super::*;

    const PROFILE: &str = "[tests]\ncommands = [[\"command\"]]\n";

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
        commit(PROFILE);
        run(&["branch", "origin/main"]);
        let Err(Error::Invalid(why)) = rules() else {
            panic!("a profile the base does not have was read");
        };
        assert!(why.starts_with("no .chaperone/profile.toml"), "{why}");

        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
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

        let known = || {
            flakes(
                Path::new("git"),
                wt,
                Instant::now() + Duration::from_secs(5),
            )
        };
        for (table, named) in [
            ("tests = [\"t\"]", "tests need a failed with a {name}"),
            ("test = [\"t\"]", "[flakes] unknown field `test`"),
        ] {
            commit(&format!("{PROFILE}[flakes]\n{table}\n"));
            run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            let Err(Error::Invalid(why)) = known() else {
                panic!("loaded: {table}");
            };
            assert!(why.contains(named), "{why}");
            assert!(rules().is_ok(), "only the rerun reads it");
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
    #[test]
    fn a_ci_table_that_names_no_job_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        let run = |args: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(wt);
            cmd.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
            assert!(cmd.args(args).output().unwrap().status.success());
        };
        run(&["init", "-q"]);
        std::fs::create_dir(wt.join(".chaperone")).unwrap();
        for (ci, loads) in [
            ("[ci]\ntests = [\"test\"]\n", true),
            ("[ci]\ntests = []\n", false),
            ("[ci]\ntests = [\" \"]\n", false),
            ("[ci]\n", false),
        ] {
            std::fs::write(wt.join(REPO_PROFILE), ci).unwrap();
            run(&["add", "-A"]);
            run(&["commit", "-q", "-m", "profile"]);
            run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            let deadline = Instant::now() + Duration::from_secs(5);
            let read = code_globs(Path::new("git"), wt, deadline);
            assert_eq!(read.is_ok(), loads, "{ci}");
        }
    }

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

    /// Which rule files a change gets, the closest first, and what is named
    /// instead of read.
    #[test]
    fn rule_files_are_those_that_match_the_change() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        let run = |args: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(wt);
            cmd.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
            assert!(cmd.args(args).output().unwrap().status.success());
        };
        run(&["init", "-q"]);
        let rules = |changed: &[&str]| {
            let deadline = Instant::now() + Duration::from_secs(5);
            repo_rules(Path::new("git"), wt, deadline, changed)
        };
        for (path, text) in [
            ("CLAUDE.md", "@AGENTS.md\nSee @docs/style.md and me@home.\n"),
            ("AGENTS.md", "root\n"),
            ("a/AGENTS.md", "a\n"),
            ("a/b/CLAUDE.md", "b\n"),
            ("c/AGENTS.md", "c\n"),
            ("docs/style.md", "style\n"),
            (
                ".claude/rules/list.md",
                "---\npaths:\n  # api\n  - \"a/**/*.rs\"\n---\nx\n",
            ),
            (
                ".claude/rules/inline.md",
                "---\npaths: [\"c/**\", 'x/*']\n---\nx\n",
            ),
            (".claude/rules/all.md", "always\n"),
            (
                ".claude/rules/exact.md",
                "---\npaths:\n  - g/(h)/$i.rs\n---\nx\n",
            ),
            (
                ".claude/rules/braces.md",
                "---\npaths: c/*.{ts,tsx}\n---\nx\n",
            ),
            (".claude/rules/open.md", "---\npaths: c/*\n"),
            (".claude/rules/data.json", "{}\n"),
            (
                ".cursor/rules/name.mdc",
                "---\nglobs: *.py,*.rs\nalwaysApply: false\n---\nx\n",
            ),
            (".cursor/rules/ts.mdc", "---\nglobs: *.ts\n---\nx\n"),
            (
                ".cursor/rules/on.mdc",
                "---\nglobs: *.ts\nalwaysApply: true\n---\nx\n",
            ),
        ] {
            std::fs::create_dir_all(wt.join(path).parent().unwrap()).unwrap();
            std::fs::write(wt.join(path), text).unwrap();
        }
        std::fs::create_dir(wt.join(".agents")).unwrap();
        let link = |to: &str, at: &str| std::os::unix::fs::symlink(to, wt.join(at)).unwrap();
        link("AGENTS.md", "a/CLAUDE.md");
        link("../../.claude/rules/all.md", ".cursor/rules/all.md");
        link("../../docs/style.md", ".cursor/rules/style.md");
        link("../../docs", ".claude/rules/shared");
        link("../..", ".claude/rules/root");
        link("/all.md", ".claude/rules/slash.md");
        link("../.claude/rules/", ".agents/rules");
        link("../../.claude/rules/inline.md", "a/b/AGENTS.md");
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "rules"]);
        assert_eq!(rules(&["a/b/x.rs"]).unwrap(), (vec![], vec![]));
        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);

        let (found, notes) = rules(&["a/b/x.rs", "g/(h)/$i.rs"]).unwrap();
        let found: Vec<_> = found.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            found,
            [
                ".claude/rules/exact.md",
                "a/b/CLAUDE.md",
                ".claude/rules/list.md",
                "a/AGENTS.md",
                ".claude/rules/all.md",
                ".claude/rules/braces.md",
                ".claude/rules/open.md",
                ".cursor/rules/name.mdc",
                ".cursor/rules/on.mdc",
                "AGENTS.md",
                "CLAUDE.md",
            ]
        );
        let unread = "the paths it is for could not be read, so it may not be for these files";
        assert_eq!(
            notes,
            [
                format!("`.claude/rules/braces.md`: {unread}"),
                format!("`.claude/rules/open.md`: {unread}"),
                "`.claude/rules/root`: a symlink, not followed".into(),
                "`.claude/rules/shared`: a symlink, not followed".into(),
                "`.claude/rules/slash.md`: a symlink, not followed".into(),
                "`.cursor/rules/style.md`: a symlink, not followed".into(),
                "`a/b/AGENTS.md`: a symlink, not followed".into(),
                "`CLAUDE.md` imports `@docs/style.md`, not followed".into(),
            ]
        );

        let gone = "1".repeat(40);
        std::fs::write(wt.join(".git/refs/remotes/origin/main"), gone + "\n").unwrap();
        assert!(rules(&["a/b/x.rs"]).is_err());
    }

    /// Git lists nothing below these, so each is named; a repo with neither
    /// them nor a rule file gets nothing.
    #[test]
    fn rule_folders_git_does_not_enter_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        let run = |args: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(wt);
            cmd.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
            assert!(cmd.args(args).output().unwrap().status.success());
        };
        let rules = |message: &str| {
            run(&["commit", "-q", "-m", message]);
            run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            let deadline = Instant::now() + Duration::from_secs(5);
            repo_rules(Path::new("git"), wt, deadline, &["a/x.rs"]).unwrap()
        };
        run(&["init", "-q"]);
        std::fs::create_dir(wt.join(".claude")).unwrap();
        std::fs::write(wt.join(".claude/settings.json"), "{}").unwrap();
        run(&["add", "-A"]);
        assert_eq!(rules("none"), (vec![], vec![]));

        run(&["rm", "-rq", ".claude"]);
        std::os::unix::fs::symlink("tools/claude", wt.join(".claude")).unwrap();
        run(&["add", "-A"]);
        for path in [".agents", ".cursor/rules/shared"] {
            let submodule = format!("160000,{},{path}", "1".repeat(40));
            run(&["update-index", "--add", "--cacheinfo", &submodule]);
        }
        let notes = [
            "`.claude`: a symlink, not followed",
            "`.agents`: a submodule, not followed",
            "`.cursor/rules/shared`: a submodule, not followed",
        ];
        assert_eq!(rules("both"), (vec![], notes.map(String::from).to_vec()));
    }
}
