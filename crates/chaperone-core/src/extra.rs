//! Each tool runs inside `bwrap`, under rules that leave it only reading; why its own read-only
//! mode is not enough is in docs/decisions/0585-extra-reviewers.md.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::{BODY_CHARS, NON_BLOCKING_SEVERITIES, NOTE_CHARS};
use crate::child::{self, Done, Failed};
use crate::ledger::{Evidence, Finding, Ledger, LedgerError, redact_text};
use crate::off_limits;
use crate::pipeline::{Check, Runner};
use crate::queue::LANE_REPO;
use crate::review::{self, FRESH, Facts, Lens, Plan, Planned, Review, Ruling, SEVERITIES};
use crate::risk::Tier;
use crate::runner::Agent;

pub const LIMIT: Duration = Duration::from_secs(20 * 60);
const CHECK_SECS: i64 = 300;
pub const CHECK: &str = "extra_check";
/// The pipeline's check that reviews when no extra reviewer answered (#715).
pub const SECOND: &str = "second_review";
pub(crate) const STAND_IN: &str = "claude";
const CHECKED_PER_REVIEWER: usize = 5;
const OUT_BYTES: usize = 16 * 1024 * 1024;
const REPO: &str = "/repo";

struct Tool {
    name: &'static str,
    /// Its arguments, none with a space in it.
    args: &'static str,
    logins: &'static [&'static str],
    rules: &'static [(&'static str, &'static str)],
    input: fn(&str) -> String,
    answer: fn(&str) -> Result<(String, Value), String>,
}

const TOOLS: [Tool; 2] = [
    Tool {
        name: "cursor-agent",
        args: "-p --mode ask --trust --output-format json",
        logins: &[".config/cursor/auth.json"],
        rules: &[(
            ".cursor/cli-config.json",
            r#"{"version":1,"permissions":{"allow":[],"deny":["Shell(**)","Shell(*)","Write(**)","WebFetch(*)","WebSearch(*)","Mcp(*:*)","Read(~/**)"]}}"#,
        )],
        input: |prompt| prompt.into(),
        answer: cursor_answer,
    },
    Tool {
        name: "agy",
        args: "--no-server --mode plan --sandbox --agent extra-reviewer \
               --model gemini-4-neon-high --input-format stream-json --output-format stream-json",
        logins: &[
            ".gemini/antigravity-cli/antigravity-oauth-token-unified",
            ".gemini/antigravity-cli/antigravity-oauth-token-unified-session",
        ],
        rules: &[
            (
                ".gemini/antigravity-cli/settings.json",
                r#"{"permissions":{"allow":["read_file(/repo)"],"deny":["command(*)","unsandboxed(*)","write_file(*)","read_url(*)","execute_url(*)","mcp(*)"]}}"#,
            ),
            (
                "review/.agents/agents/extra-reviewer.md",
                "---\nname: extra-reviewer\ndescription: Reviews a change, reading only.\n\
                 mainAgent: true\ntools: [read_file]\n---\nYou review code. You only read files.\n",
            ),
        ],
        input: |prompt| {
            let text = json!([{"type": "text", "text": prompt}]);
            json!({"event": "user", "message": {"role": "user", "content": text}}).to_string()
        },
        answer: agy_answer,
    },
];

impl Tool {
    fn model(&self) -> Option<&'static str> {
        let mut args = self.args.split(' ').skip_while(|a| *a != "--model");
        args.nth(1)
    }
}

pub fn names() -> [&'static str; 2] {
    TOOLS.each_ref().map(|t| t.name)
}

pub struct Reviewer {
    pub name: String,
    pub bin: Option<PathBuf>,
    pub bwrap: Option<PathBuf>,
    pub home: PathBuf,
    pub resting: Option<Resting>,
    /// One more try after a failure that was not its time limit.
    pub again: bool,
}

pub struct Resting {
    pub why: String,
    pub since: String,
}

/// Its last three runs on this ledger, in any repo, gave no answer and the newest is under an hour
/// old. A skipped row is no run.
pub fn resting(ledger: &Ledger, name: &str) -> Result<Option<Resting>, LedgerError> {
    let sql = "SELECT max(at), strftime('%Y-%m-%dT%H:%M:%fZ', max(at), '+1 hour') AS until FROM (
                 SELECT at, row.value->>'$.ran' AS ran
                   FROM events, json_each(payload_json, '$.extra') AS row
                  WHERE kind = 'check.finished' AND json_extract(payload_json, '$.check') = 'review'
                    AND json_extract(payload_json, '$.producer.kind') = 'harness'
                    AND row.value->>'$.reviewer' = ?1 AND row.value->>'$.skipped' IS NULL
                  ORDER BY events.id DESC LIMIT 3)
               HAVING count(*) = 3 AND sum(ran) = 0
                  AND until > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
    let found = ledger.conn().query_row(sql, [name], |r| {
        let until: String = r.get(1)?;
        Ok(Resting {
            why: format!("no answer in its last 3 runs, tried again after {until}"),
            since: r.get(0)?,
        })
    });
    Ok(found.optional()?)
}

/// A reviewer whose last three runs or more gave no answer.
pub struct Silent {
    /// Of its third miss since it last answered, so one outage is one thing to decide.
    pub id: String,
    pub at: String,
    pub said: String,
}

/// Those whose third miss was on a lane of `repo`: one orchestrator hears of each.
pub fn silent(ledger: &Ledger, repo: &str) -> Result<Vec<Silent>, LedgerError> {
    let mut stmt = ledger.conn().prepare(&format!(
        "WITH runs AS (
           SELECT events.id, at, lane_id, row.value->>'$.ran' AS ran
             FROM events, json_each(payload_json, '$.extra') AS row
            WHERE kind = 'check.finished' AND json_extract(payload_json, '$.check') = 'review'
              AND json_extract(payload_json, '$.producer.kind') = 'harness'
              AND row.value->>'$.reviewer' = ?1 AND row.value->>'$.skipped' IS NULL
         ), missed AS (
           SELECT * FROM runs WHERE id > coalesce((SELECT max(id) FROM runs WHERE ran = 1), 0)
         )
         SELECT third.id, third.at, (SELECT count(*) FROM missed), (SELECT min(at) FROM missed)
           FROM (SELECT * FROM missed ORDER BY id LIMIT 1 OFFSET 2) AS third
           JOIN lanes ON lanes.id = third.lane_id
          WHERE {LANE_REPO} = ?2 COLLATE NOCASE"
    ))?;
    let mut out = Vec::new();
    for name in names() {
        let row = stmt.query_row(params![name, repo], |r| {
            let (id, at, n, since): (i64, _, i64, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            Ok(Silent {
                id: format!("resting:{id}:{name}"),
                at,
                said: format!(
                    "extra reviewer {name} gave no answer in {n} runs since {since}: it is skipped \
                     for an hour after each miss, then tried again"
                ),
            })
        });
        out.extend(row.optional()?);
    }
    Ok(out)
}

/// On a review that showed the whole change, not only the diff since the last.
const WHOLE: &str = "json_extract(payload_json, '$.reviewed_since') IS NULL";

/// Lane `work`'s newest whole review (0 for none) and the `extra` rows of those that were shown
/// the whole change since: its own, and the [`stand_in`]'s on a later review. Each with whether
/// the commit it was on was high risk by then.
fn whole(conn: &Connection, work: i64) -> Result<(i64, Vec<(Value, bool)>), LedgerError> {
    let sql = format!("SELECT coalesce(max(id), 0) FROM events WHERE {FRESH} AND {WHOLE}");
    let id: i64 = conn.query_row(&sql, [work], |r| r.get(0))?;
    let mut stmt = conn.prepare(
        "SELECT row.value, 'high' IS (SELECT diff.payload_json->>'$.risk.tier' FROM events AS diff
                   WHERE diff.lane_id = ?1 AND diff.kind = 'check.finished' AND diff.id < events.id
                     AND diff.payload_json->>'$.check' = 'diff'
                     AND diff.payload_json->>'$.producer.kind' = 'harness'
                     AND diff.payload_json->>'$.head_sha' = events.payload_json->>'$.head_sha'
                   ORDER BY diff.id DESC LIMIT 1)
           FROM events, json_each(payload_json, '$.extra') AS row
          WHERE lane_id = ?1 AND kind = 'check.finished'
            AND json_extract(payload_json, '$.check') = 'review'
            AND json_extract(payload_json, '$.producer.kind') = 'harness'
            AND json_extract(payload_json, '$.complete') = 1
            AND (events.id = ?2 OR events.id > ?2 AND row.value->>'$.reviewer' = ?3)
          ORDER BY events.id",
    )?;
    let row = |r: &rusqlite::Row<'_>| Ok((r.get::<_, String>(0)?, r.get(1)?));
    let mut out = Vec::new();
    for row in stmt.query_map(params![work, id, STAND_IN], row)? {
        let (row, high) = row?;
        out.push((serde_json::from_str(&row).map_err(io::Error::other)?, high));
    }
    Ok((id, out))
}

fn waived(
    conn: &Connection,
    work: i64,
    since: i64,
) -> Result<Option<(String, String)>, LedgerError> {
    let sql = "SELECT coalesce(actor_agent, 'unknown'), payload_json->>'$.note' FROM events
          WHERE lane_id = ?1 AND kind = 'check.finished' AND id > ?2
            AND json_extract(payload_json, '$.check') = 'second_review_waiver'
          ORDER BY id DESC LIMIT 1";
    let row = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?));
    Ok(conn.query_row(sql, [work, since], row).optional()?)
}

/// Whether a second model that saw the whole change of lane `work` answered on a high-risk
/// commit, or that was waived.
pub(crate) fn settled(conn: &Connection, work: i64) -> Result<bool, LedgerError> {
    let (id, rows) = whole(conn, work)?;
    Ok(rows.iter().any(|(row, high)| *high && row["ran"] == true)
        || waived(conn, work, id)?.is_some())
}

/// What the PR body and the merge page say, never in a tool's own words.
pub struct Second {
    pub answered: bool,
    pub said: String,
}

pub fn second(ledger: &Ledger, work: i64) -> Result<Second, LedgerError> {
    let (id, rows) = whole(ledger.conn(), work)?;
    if id == 0 && rows.is_empty() {
        return Ok(Second {
            answered: false,
            said: "none, as no whole review ran".into(),
        });
    }
    let now_high = ledger.risk(work, "")?.tier == Tier::High;
    let (mut by, mut silent) = (Vec::new(), Vec::new());
    for (row, high) in &rows {
        let name = row["reviewer"].as_str().unwrap_or_default();
        let who = match row["model"].as_str() {
            Some(model) => format!("{model} ({name})"),
            None => name.to_string(),
        };
        match (row["ran"] == true, row["skipped"].as_str()) {
            (true, _) if now_high && !high => {
                silent.push(format!("{who} answered before the change was high risk"));
            }
            (true, _) => by.push(who),
            (_, Some(why)) => silent.push(format!("{who} skipped, {why}")),
            _ => silent.push(format!("{who} did not answer")),
        }
    }
    let answered = !by.is_empty();
    let mut said = vec![match answered {
        true => format!("by {}", by.join(" and ")),
        false => "none".into(),
    }];
    if rows.is_empty() {
        said.push("no second reviewer is set up".into());
    }
    said.append(&mut silent);
    let waived = waived(ledger.conn(), work, id)?;
    if let Some((who, why)) = waived.filter(|_| !answered) {
        said.push(format!("{who} decided to go on without one: {why}"));
    }
    Ok(Second {
        answered,
        said: said.join("; "),
    })
}

const HEAD: &str = "# An extra review\n\nYou did not write the change below and owe its author \
nothing. Its commit is checked out read-only in `/repo`: every path below is relative to that \
folder. You can only read files, so run nothing and ask nothing. Look for what a user or \
production would meet: wrong results, lost data, crashes, holes, a goal not met. Leave out style, \
naming and missing tests.

Answer with one JSON object and nothing else: {\"findings\": [{\"severity\": \"blocker\" | \
\"risk\" | \"question\", \"title\": \"one line\", \"body\": \"how it fails, with the input that \
reaches it\", \"path\": \"relative to /repo\", \"line\": 12}]}. `line` is null when there is no \
single line. An empty list is a fine answer.\n\n";

fn prompt(facts: &Facts) -> String {
    format!(
        "{HEAD}## What the change is for\n\n{}\n{}{}\n{}",
        review::fenced("", &facts.goal),
        review::smoke(&facts.smoke),
        review::material(facts).0,
        review::TRAILER
    )
}

pub fn beside<T>(
    reviewers: &[Reviewer],
    dir: &Path,
    facts: &Facts,
    store: &Evidence,
    limit: Duration,
    main: impl FnOnce(&OnceLock<Instant>) -> io::Result<T>,
) -> (io::Result<T>, Vec<Value>) {
    let end = OnceLock::new();
    if reviewers.is_empty() {
        return (main(&end), Vec::new());
    }
    let prompt = prompt(facts);
    std::thread::scope(|s| {
        let (prompt, end) = (&prompt, &end);
        let started: Vec<_> = reviewers
            .iter()
            .map(|r| s.spawn(move || r.row(dir, prompt, store, end, limit)))
            .collect();
        let done = main(end);
        if done.is_err() {
            let _ = end.set(Instant::now());
        }
        let rows = started.into_iter().zip(reviewers).map(|(t, r)| {
            let lost = |_| json!({"reviewer": r.name, "ran": false, "error": "it panicked"});
            t.join().unwrap_or_else(lost)
        });
        (done, rows.collect())
    })
}

impl Reviewer {
    fn row(
        &self,
        dir: &Path,
        prompt: &str,
        store: &Evidence,
        end: &OnceLock<Instant>,
        limit: Duration,
    ) -> Value {
        let first = self.run(dir, prompt, store, end, limit);
        let failed = first["error"].is_string() && first["timed_out"] != true;
        if !self.again || !failed || end.get().is_some() {
            return first;
        }
        let mut second = self.run(dir, prompt, store, end, limit);
        second["first_error"] = first["error"].clone();
        second
    }

    fn run(
        &self,
        dir: &Path,
        prompt: &str,
        store: &Evidence,
        end: &OnceLock<Instant>,
        limit: Duration,
    ) -> Value {
        let started = Instant::now();
        let mut row = json!({"reviewer": self.name, "usage": null, "findings": []});
        if let Some(model) = self.tool().and_then(Tool::model) {
            row["model"] = json!(model);
        }
        if let Some(rest) = &self.resting {
            row["ran"] = json!(false);
            row["skipped"] = json!(rest.why);
            row["since"] = json!(rest.since);
            return row;
        }
        let said = self.ask(dir, prompt, end, limit).and_then(|(tool, done)| {
            let out = String::from_utf8_lossy(&done.out).into_owned();
            let err = String::from_utf8_lossy(&done.err);
            let answered = done.status.success() && !done.timed_out;
            let printed = if answered {
                &out
            } else {
                &format!("{out}\n{err}")
            };
            row["answer_ref"] = json!(store.put(printed).ok().map(|kept| kept.hash));
            if done.timed_out {
                row["timed_out"] = json!(true);
                return Err(late(limit));
            }
            if done.cut {
                return Err(format!("its answer is past {OUT_BYTES} bytes"));
            }
            if !answered {
                let said = (tool.answer)(&out).err().unwrap_or_default();
                return Err(format!("{}: {said} {}", done.status, err.trim()));
            }
            let (text, mut usage) = (tool.answer)(&out)?;
            if let Some(counts) = usage.as_object_mut() {
                counts.retain(|_, n| n.is_number());
            }
            row["usage"] = usage;
            self.findings(&text)
        });
        row["ran"] = json!(said.is_ok());
        row["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
        match said {
            Ok(found) => row["findings"] = json!(found),
            Err(why) => row["error"] = json!(review::cut(&why, NOTE_CHARS)),
        }
        row
    }

    fn tool(&self) -> Option<&'static Tool> {
        TOOLS.iter().find(|t| t.name == self.name)
    }

    fn ask(
        &self,
        dir: &Path,
        prompt: &str,
        end: &OnceLock<Instant>,
        limit: Duration,
    ) -> Result<(&'static Tool, Done), String> {
        let tool = self.tool().ok_or("not a tool Chaperone knows")?;
        let mut cmd = self.boxed(tool, dir)?;
        let input = (tool.input)(prompt);
        let last = Instant::now() + limit;
        let deadline = || *end.get().unwrap_or(&last);
        let done = child::run_until(&mut cmd, Some(input.as_bytes()), &deadline, OUT_BYTES);
        let done = done.map_err(|e| match e {
            Failed::Spawn(e) => format!("not run: bwrap did not start: {e}"),
            Failed::TimedOut => late(limit),
            Failed::Wait(e) => e.to_string(),
        })?;
        Ok((tool, done))
    }

    fn boxed(&self, tool: &Tool, dir: &Path) -> Result<Command, String> {
        let bin = self.bin.as_ref();
        let bin = bin.ok_or_else(|| format!("not run: no {} on PATH", self.name))?;
        let bwrap = self.bwrap.as_ref();
        let bwrap = bwrap.ok_or("not run: this machine has no bwrap to hold it to reading")?;
        let mut cmd = Command::new(bwrap);
        cmd.env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .args(["--unshare-all", "--share-net"])
            .args(["--die-with-parent", "--new-session"])
            .args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"])
            .arg("--tmpfs")
            .arg(&self.home);
        for root in ["usr", "etc", "opt", "bin", "sbin", "lib", "lib64"] {
            let root = Path::new("/").join(root);
            if let Ok(to) = root.read_link() {
                cmd.arg("--symlink").arg(to).arg(root);
            } else if root.is_dir() {
                cmd.arg("--ro-bind").arg(&root).arg(root);
            }
        }
        let mut show = |from: &Path, to: &Path| {
            cmd.arg("--ro-bind").arg(from).arg(to);
        };
        // Where `/etc/resolv.conf` leads, often under `/run`.
        if let Ok(dns) = Path::new("/etc/resolv.conf").canonicalize()
            && !dns.starts_with("/etc")
        {
            show(&dns, &dns);
        }
        show(dir, Path::new(REPO));
        for login in tool.logins {
            let from = self.home.join(login);
            if !from.is_file() {
                return Err(format!("not run: no login at ~/{login}"));
            }
            show(&from, &self.home.join(".login").join(login));
        }
        let real = bin.canonicalize().map_err(|e| format!("not run: {e}"))?;
        let linked = real != *bin;
        // A linked program is one file of an install that needs the rest.
        let install = real.parent().filter(|_| linked).unwrap_or(&real);
        let shown = |p: &Path| ["/usr", "/opt", "/bin"].iter().any(|d| p.starts_with(d));
        if !shown(install) {
            show(install, install);
        }
        if linked && !shown(bin) {
            cmd.arg("--symlink").arg(&real).arg(bin);
        }
        // Started in an empty folder: both tools run the hooks of the folder they start in.
        let script = "umask 077; cp -R .login/. . && mkdir review || exit 1
            while [ \"$1\" != -- ]; do
                mkdir -p \"${1%/*}\" && printf %s \"$2\" > \"$1\" || exit 1; shift 2
            done
            shift; cd review && exec \"$@\"";
        cmd.arg("--chdir").arg(&self.home);
        cmd.args(["/bin/sh", "-c", script, "sh"]);
        for (path, text) in tool.rules {
            cmd.args([path, text]);
        }
        cmd.arg("--").arg(bin).args(tool.args.split(' '));
        Ok(cmd)
    }

    /// The findings in `text`, which may have words around its JSON object.
    fn findings(&self, text: &str) -> Result<Vec<Finding>, String> {
        let mut objects = text.match_indices('{').filter_map(|(at, _)| {
            let mut values = serde_json::Deserializer::from_str(&text[at..]).into_iter::<Value>();
            values.next()?.ok().filter(|v| v["findings"].is_array())
        });
        let answer = objects
            .next_back()
            .ok_or("its answer has no findings JSON")?;
        findings(&self.name, answer)
    }
}

/// The findings of `answer`, as `extra_check` gets them.
fn findings(by: &str, answer: Value) -> Result<Vec<Finding>, String> {
    let mut found = review::findings(by, answer)?;
    for f in &mut found {
        *f = review::stored(f);
        f.rest.remove("lens");
        f.rest.insert("found_by".into(), json!(by));
        f.rest.insert("status".into(), json!("unconfirmed"));
        let path = f.path.take().unwrap_or_default();
        let path = path.strip_prefix(REPO).unwrap_or(&path);
        // The ledger refuses a payload whose path looks like a secret.
        f.path = Some(redact_text(path.trim_start_matches('/')).0);
    }
    Ok(found)
}

/// The pipeline's own [`SECOND`] session on the whole change, as a row of the extra reviewers'.
pub fn stand_in(
    p: &Planned<'_>,
    claude: &Agent,
    dir: &Path,
    facts: &Facts,
    store: &Evidence,
) -> io::Result<(Lens, Value)> {
    let given = review::smoke(&facts.smoke) + &review::material(facts).0;
    let prompt = review::prompt(p, &facts.goal, &Value::Null, &given);
    let session = review::one(p, claude, dir, prompt, &review::schema(), store, |out| {
        findings(STAND_IN, out)
    })?;
    let mut row = session.session();
    row["reviewer"] = json!(STAND_IN);
    row["usage"] = row["tokens"].take();
    row["findings"] = json!(session.outcome.as_deref().unwrap_or_default());
    Ok((session, row))
}

const CHECK_HEAD: &str = "# Check what other reviewers found

Reviewers from other tools read the change below. Some of what they say is right and some is \
not. You did not write the change or the findings. Rule on each finding under `To rule on` \
against the code: you are in a read-only checkout of the commit. Go to the lines it names, their \
callers and the repo's written rules, and look for the reason it is wrong.

- `verified`: it holds. You can name the file and line that fails and the input that reaches it.
- `refuted`: it is wrong. You can name the file and line that answers it.
- `unproven`: neither, or the base already has the problem and the change neither copies nor newly \
reaches it.

`same_as`: when a finding is the same bug (the same failure at the same place, however it is \
worded) as one under `The main review's findings`, or as another one you rule on, the other's \
key; else null. Rule on it all the same.

`why` is one or two sentences that cite the file and line. Rule once on each key. Leave out only \
one you cannot decide. Severity, style and the work a fix takes are no reasons.";

const REPEATS: &str = "\n`same_as` may name one of these too, by its `key`, when a finding is that \
same failure at the same place. It is null when this commit makes a waived one new, when you can \
show that the `reason` it was waived for is wrong, and for a bug that is only like it or near it.\n";

#[allow(clippy::too_many_arguments)]
pub fn confirm(
    plan: &Plan<'_>,
    claude: &Agent,
    dir: &Path,
    facts: &Facts,
    rows: &mut [Value],
    review: &mut Review,
    earlier: &[Finding],
    store: &Evidence,
) -> io::Result<Option<Lens<Vec<Ruling>>>> {
    let rank = |f: &Value| SEVERITIES.iter().position(|s| f["severity"] == *s);
    let mut offered = Vec::new();
    for row in rows.iter_mut() {
        let Some(found) = row["findings"].as_array_mut() else {
            continue;
        };
        found.sort_by_key(rank);
        offered.extend(found.iter().take(CHECKED_PER_REVIEWER).cloned());
        let more = found.len().saturating_sub(CHECKED_PER_REVIEWER);
        if more > 0 {
            row["not_checked"] = json!(more);
        }
    }
    let Some(own) = plan.lenses.first() else {
        return Ok(None);
    };
    if offered.is_empty() {
        return Ok(None);
    }
    let standing: Vec<Value> = (review.found()).map(|f| json!(review::stored(f))).collect();
    let lines = |found: &[Value]| {
        let line = |f: &Value| {
            let line = json!({"key": f["finding_key"], "severity": f["severity"],
                "title": f["title"], "body": f["body"], "path": f["path"], "line": f["line"]});
            line.to_string() + "\n"
        };
        review::fenced("jsonl", &found.iter().map(line).collect::<String>())
    };
    let known = match earlier {
        [] => String::new(),
        _ => review::earlier_section(earlier) + REPEATS,
    };
    let shown = format!(
        "{}{known}\n## The main review's findings\n\n{}\n## To rule on\n\n{}",
        review::lens_change(facts).0,
        lines(&standing),
        lines(&offered)
    ) + &off_limits::rulings(facts);
    let check = Check {
        runner: own.check.runner.clone(),
        prompt: CHECK.into(),
        prompt_sha256: format!("{:x}", Sha256::digest(CHECK_HEAD)),
        text: CHECK_HEAD.into(),
    };
    let runner = Runner {
        timeout_secs: CHECK_SECS,
        ..own.runner.clone()
    };
    let session = Planned {
        lens: CHECK,
        check: &check,
        runner: &runner,
    };
    let key = |f: &Value| f["finding_key"].as_str().unwrap_or_default().to_string();
    let keys: BTreeSet<_> = offered.iter().map(key).collect();
    let others: Vec<_> = standing
        .iter()
        .chain(&offered)
        .map(|f| json!(key(f)))
        .chain(earlier.iter().map(|f| json!(f.finding_key)))
        .collect();
    let others = [others, vec![Value::Null]].concat();
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["rulings"],
        "properties": {"rulings": {"type": "array", "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["key", "verdict", "why", "same_as"],
            "properties": {
                "key": {"type": "string", "enum": keys},
                "verdict": {"type": "string", "enum": ["verified", "refuted", "unproven"]},
                "why": {"type": "string"},
                "same_as": {"type": ["string", "null"], "enum": others},
            },
        }}},
    });
    let schema = off_limits::asked(schema, "rulings", facts);
    let prompt = review::prompt(&session, &facts.goal, &Value::Null, &shown);
    let checked = review::one(&session, claude, dir, prompt, &schema, store, |out| {
        let rulings = review::rulings(out)?;
        let mut ruled = BTreeSet::new();
        for r in &rulings {
            let known = ["verified", "refuted", "unproven"].contains(&&*r.verdict);
            if !known || !keys.contains(&r.key) || !ruled.insert(&r.key) || r.why.trim().is_empty()
            {
                return Err(format!("not a ruling it may give on {:?}", r.key));
            }
        }
        Ok(rulings)
    })?;
    let repeats = store_confirmed(&checked, &offered, &standing, earlier, review, facts)?;
    for r in checked.outcome.iter().flatten() {
        let found = rows
            .iter_mut()
            .filter_map(|row| row["findings"].as_array_mut());
        let Some(f) = found.flatten().find(|f| f["finding_key"] == r.key) else {
            continue;
        };
        let mut holds = r.verdict == "verified";
        let mut why = r.why.clone();
        if let Some(first) = repeats.get(&r.key) {
            f["same_as"] = json!(first.finding_key);
            if review::waived(first) {
                holds = false;
                why = format!("waived before: {why}");
            }
        }
        f["status"] = json!(if holds { "confirmed" } else { "dropped" });
        f["reason"] = json!(review::cut(&why, BODY_CHARS));
    }
    Ok(Some(checked))
}

/// The confirmed findings an `earlier` one already answers for are not stored but returned, by key.
fn store_confirmed<'a>(
    checked: &Lens<Vec<Ruling>>,
    offered: &[Value],
    standing: &[Value],
    earlier: &'a [Finding],
    review: &mut Review,
    facts: &Facts,
) -> io::Result<BTreeMap<String, &'a Finding>> {
    let mut repeats = BTreeMap::new();
    let key = |f: &Value| f["finding_key"].as_str().unwrap_or_default().to_string();
    let mut stored_as: BTreeMap<String, String> =
        standing.iter().map(|f| (key(f), key(f))).collect();
    let blocks = |severity: &str| !NON_BLOCKING_SEVERITIES.contains(&severity);
    let light = |severity: &str| severity != "question" && !blocks(severity);
    let same: BTreeMap<&str, &str> = (checked.outcome.iter().flatten())
        .filter(|r| r.verdict == "verified")
        .filter_map(|r| Some((r.key.as_str(), r.same_as.as_deref()?)))
        .collect();
    let root = |key: &str| {
        let mut seen = vec![key];
        while let Some(next) = same.get(seen[seen.len() - 1]) {
            if let Some(at) = seen.iter().position(|k| k == next) {
                return seen[at..].iter().min().unwrap_or(next).to_string();
            }
            seen.push(next);
        }
        seen[seen.len() - 1].to_string()
    };
    let rulings = checked.outcome.iter().flatten();
    for r in rulings.filter(|r| r.verdict == "verified") {
        let Some(f) = offered.iter().find(|f| f["finding_key"] == r.key) else {
            continue;
        };
        let root = root(&r.key);
        let mut f: Finding = serde_json::from_value(f.clone()).map_err(io::Error::other)?;
        let first = earlier.iter().find(|f| f.finding_key == root);
        let settles =
            |e: &&Finding| review::waived(e) && (light(&f.severity) || blocks(&e.severity));
        if let Some(first) = first.filter(|e| settles(e) || review::blocks(e)) {
            repeats.insert(r.key.clone(), first);
            continue;
        }
        let by = f.rest.remove("found_by").unwrap_or_default();
        // #706: a confirmed question is a risk.
        if f.severity == "question" {
            f.severity = "risk".into();
            f.rest.insert("raised_as".into(), json!("question"));
        }
        off_limits::settle_ruled(&mut f, r, facts);
        let to = stored_as.entry(root).or_insert(r.key.clone());
        let own = review
            .lenses
            .iter_mut()
            .filter_map(|l| l.outcome.as_mut().ok());
        let mut stored = own.flatten().chain(&mut review.raised);
        if let Some(first) = stored.find(|f| f.finding_key == *to) {
            let lens = first.rest.get("lens").cloned().unwrap_or_default();
            let names = first.rest.entry("found_by").or_insert(json!([lens]));
            if let Some(names) = names.as_array_mut().filter(|n| !n.contains(&by)) {
                names.push(by);
            }
            // The same line out of date, whatever place this one gave.
            let stale = r
                .out_of_date
                .as_deref()
                .is_some_and(|now| !now.trim().is_empty())
                && first.rest.contains_key(off_limits::FIELD);
            if blocks(&f.severity) && !blocks(&first.severity) && !stale {
                let own = std::mem::replace(&mut first.severity, f.severity);
                first.rest.entry("raised_as").or_insert(json!(own));
                first.rest.remove(off_limits::FIELD);
            }
            continue;
        }
        f.rest.remove("status");
        f.rest.insert("lens".into(), by.clone());
        f.rest.insert("found_by".into(), json!([by]));
        review.raised.push(f);
    }
    Ok(repeats)
}

fn late(limit: Duration) -> String {
    format!("no answer in {} s", limit.as_secs())
}

fn cursor_answer(out: &str) -> Result<(String, Value), String> {
    let said: Value = serde_json::from_str(out.trim()).map_err(|_| "no result in its output")?;
    let text = said["result"].as_str().unwrap_or_default().to_string();
    match said["is_error"] == false {
        true => Ok((text, said["usage"].clone())),
        false => Err(text),
    }
}

fn agy_answer(out: &str) -> Result<(String, Value), String> {
    let events = out.lines().filter_map(|l| serde_json::from_str(l).ok());
    let events: Vec<Value> = events.collect();
    let last = |event: &str| events.iter().rfind(|e| e["event"] == event);
    let result = &last("result").ok_or("no result in its output")?["result"];
    if result["status"] != "SUCCESS" {
        return Err(result["error"].as_str().unwrap_or("it failed").to_string());
    }
    if last("init").is_none_or(|e| e["init"]["agent"] != "extra-reviewer") {
        return Err("it did not run as the agent that only reads".into());
    }
    let text = result["response"].as_str().unwrap_or_default();
    Ok((text.to_string(), result["usage"].clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_and_the_time_limit_change_only_on_purpose() {
        let agy = TOOLS.iter().find(|t| t.name == "agy").unwrap();
        let args: Vec<_> = agy.args.split(' ').collect();
        let model = args.iter().position(|a| *a == "--model").unwrap();
        assert_eq!(args[model + 1], "gemini-4-neon-high");
        assert_eq!(LIMIT, Duration::from_secs(1200));
    }
}
