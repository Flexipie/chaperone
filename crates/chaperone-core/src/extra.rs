//! Each tool runs inside `bwrap`, under rules that leave it only reading; why its own read-only
//! mode is not enough is in docs/decisions/0585-extra-reviewers.md.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::{BODY_CHARS, NON_BLOCKING_SEVERITIES, NOTE_CHARS};
use crate::child::{self, Done, Failed};
use crate::ledger::{Evidence, Finding, Ledger, LedgerError, redact_text};
use crate::pipeline::{Check, Runner};
use crate::review::{self, Agents, Facts, Lens, Plan, Planned, Review, Ruling, SEVERITIES};

pub const WAIT: Duration = Duration::from_secs(180);
const WITH_CHECK: Duration = Duration::from_secs(300);
pub const CHECK: &str = "extra_check";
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
        args: "--no-server --mode plan --sandbox --agent extra-reviewer --effort low \
               --input-format stream-json --output-format stream-json",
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

pub fn names() -> [&'static str; 2] {
    TOOLS.each_ref().map(|t| t.name)
}

pub struct Reviewer {
    pub name: String,
    pub bin: Option<PathBuf>,
    pub bwrap: Option<PathBuf>,
    pub home: PathBuf,
    pub resting: Option<Resting>,
}

/// Why a reviewer is skipped now, and the time of its last miss.
pub struct Resting {
    pub why: String,
    pub since: String,
}

/// Whether reviewer `name` is skipped: its last three runs on this ledger, in any repo, gave no
/// answer and the newest is under a day old. A skipped row is no run.
pub fn resting(ledger: &Ledger, name: &str) -> Result<Option<Resting>, LedgerError> {
    let sql = "SELECT max(at), strftime('%Y-%m-%dT%H:%M:%fZ', max(at), '+1 day') AS until FROM (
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

/// Each reviewer that did not answer in lane `work`'s newest review that had any, for the PR
/// body: never in the tool's own words.
pub fn unanswered(ledger: &Ledger, work: i64) -> Result<Vec<String>, LedgerError> {
    let sql = "SELECT row.value->>'$.reviewer', row.value->>'$.skipped'
                 FROM events, json_each(payload_json, '$.extra') AS row
                WHERE row.value->>'$.ran' = 0 AND events.id = (
                  SELECT max(id) FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
                     AND json_extract(payload_json, '$.check') = 'review'
                     AND json_extract(payload_json, '$.producer.kind') = 'harness'
                     AND json_extract(payload_json, '$.extra') IS NOT NULL)";
    let mut rows = ledger.conn().prepare(sql)?;
    let rows = rows.query_map([work], |r| {
        let (name, skipped): (String, Option<String>) = (r.get(0)?, r.get(1)?);
        Ok(match skipped {
            Some(why) => format!("{name} skipped, {why}"),
            None => format!("{name} did not answer"),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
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
        review::change(facts).0,
        review::notes(facts),
        review::TRAILER
    )
}

pub fn beside<T>(
    reviewers: &[Reviewer],
    dir: &Path,
    facts: &Facts,
    store: &Evidence,
    wait: Duration,
    main: impl FnOnce() -> T,
) -> (T, Vec<Value>) {
    if reviewers.is_empty() {
        return (main(), Vec::new());
    }
    let (prompt, end) = (prompt(facts), OnceLock::new());
    std::thread::scope(|s| {
        let (prompt, end) = (&prompt, &end);
        let started: Vec<_> = reviewers
            .iter()
            .map(|r| s.spawn(move || r.row(dir, prompt, store, end, wait)))
            .collect();
        let done = main();
        let _ = end.set(Instant::now() + wait);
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
        wait: Duration,
    ) -> Value {
        let started = Instant::now();
        let mut row = json!({"reviewer": self.name, "usage": null, "findings": []});
        if let Some(rest) = &self.resting {
            row["ran"] = json!(false);
            row["skipped"] = json!(rest.why);
            row["since"] = json!(rest.since);
            return row;
        }
        let said = self.ask(dir, prompt, end, wait).and_then(|(tool, done)| {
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
                return Err(late(wait));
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

    fn ask(
        &self,
        dir: &Path,
        prompt: &str,
        end: &OnceLock<Instant>,
        wait: Duration,
    ) -> Result<(&'static Tool, Done), String> {
        let tool = TOOLS.iter().find(|t| t.name == self.name);
        let tool = tool.ok_or("not a tool Chaperone knows")?;
        let mut cmd = self.boxed(tool, dir)?;
        let input = (tool.input)(prompt);
        let deadline = || *end.get().unwrap_or(&(Instant::now() + wait));
        let done = child::run_until(&mut cmd, Some(input.as_bytes()), &deadline, OUT_BYTES);
        let done = done.map_err(|e| match e {
            Failed::Spawn(e) => format!("not run: bwrap did not start: {e}"),
            Failed::TimedOut => late(wait),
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
        let mut found = review::findings(&self.name, answer)?;
        for f in &mut found {
            *f = review::stored(f);
            f.rest.remove("lens");
            f.rest.insert("found_by".into(), json!(self.name));
            f.rest.insert("status".into(), json!("unconfirmed"));
            let path = f.path.take().unwrap_or_default();
            let path = path.strip_prefix(REPO).unwrap_or(&path);
            // The ledger refuses a payload whose path looks like a secret.
            f.path = Some(redact_text(path.trim_start_matches('/')).0);
        }
        Ok(found)
    }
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn confirm(
    plan: &Plan<'_>,
    agents: &Agents<'_>,
    dir: &Path,
    facts: &Facts,
    rows: &mut [Value],
    review: &mut Review,
    verifier: Option<&Lens<Vec<Ruling>>>,
    ended: Instant,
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
    let Some(own) = plan.verifier.as_ref().or(plan.lenses.first()) else {
        return Ok(None);
    };
    let failed = review.lenses.iter().any(|l| l.outcome.is_err())
        || verifier.is_some_and(|v| v.outcome.is_err());
    if offered.is_empty() || failed {
        return Ok(None);
    }
    let ruled = verifier.and_then(|v| v.outcome.as_ref().ok());
    let fell = |f: &Finding| {
        let mut ruled = ruled.into_iter().flatten();
        ruled.any(|r| r.key == f.finding_key && r.verdict != "verified")
    };
    let standing: Vec<Value> = (review.found().filter(|f| !fell(f)))
        .map(|f| json!(review::stored(f)))
        .collect();
    let lines = |found: &[Value]| {
        let line = |f: &Value| {
            let line = json!({"key": f["finding_key"], "severity": f["severity"],
                "title": f["title"], "body": f["body"], "path": f["path"], "line": f["line"]});
            line.to_string() + "\n"
        };
        review::fenced("jsonl", &found.iter().map(line).collect::<String>())
    };
    let shown = format!(
        "{}\n## The main review's findings\n\n{}\n## To rule on\n\n{}",
        review::change(facts).0,
        lines(&standing),
        lines(&offered)
    );
    let check = Check {
        runner: own.check.runner.clone(),
        prompt: CHECK.into(),
        prompt_sha256: format!("{:x}", Sha256::digest(CHECK_HEAD)),
        text: CHECK_HEAD.into(),
    };
    let left = WITH_CHECK.saturating_sub(ended.elapsed()).as_secs();
    let runner = Runner {
        timeout_secs: left as i64,
        ..own.runner.clone()
    };
    let session = Planned {
        lens: CHECK,
        check: &check,
        runner: &runner,
        min_code_lines: None,
        fallback: None,
    };
    let key = |f: &Value| f["finding_key"].as_str().unwrap_or_default().to_string();
    let keys: BTreeSet<_> = offered.iter().map(key).collect();
    let others: Vec<_> = standing
        .iter()
        .chain(&offered)
        .map(|f| json!(key(f)))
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
    let prompt = review::prompt(&session, &facts.goal, &Value::Null, &shown);
    let checked = review::one(&session, agents, dir, prompt, &schema, store, |out| {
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
    for r in checked.outcome.iter().flatten() {
        let found = rows
            .iter_mut()
            .filter_map(|row| row["findings"].as_array_mut());
        let Some(f) = found.flatten().find(|f| f["finding_key"] == r.key) else {
            continue;
        };
        let holds = r.verdict == "verified";
        f["status"] = json!(if holds { "confirmed" } else { "dropped" });
        f["reason"] = json!(review::cut(&r.why, BODY_CHARS));
    }
    store_confirmed(&checked, &offered, &standing, review)?;
    Ok(Some(checked))
}

fn store_confirmed(
    checked: &Lens<Vec<Ruling>>,
    offered: &[Value],
    standing: &[Value],
    review: &mut Review,
) -> io::Result<()> {
    let key = |f: &Value| f["finding_key"].as_str().unwrap_or_default().to_string();
    let mut stored_as: BTreeMap<String, String> =
        standing.iter().map(|f| (key(f), key(f))).collect();
    let blocks = |severity: &str| !NON_BLOCKING_SEVERITIES.contains(&severity);
    let same: BTreeMap<&str, &str> = (checked.outcome.iter().flatten())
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
        let mut f: Finding = serde_json::from_value(f.clone()).map_err(io::Error::other)?;
        let by = f.rest.remove("found_by").unwrap_or_default();
        let to = stored_as.entry(root(&r.key)).or_insert(r.key.clone());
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
            if blocks(&f.severity) && !blocks(&first.severity) {
                let own = std::mem::replace(&mut first.severity, f.severity);
                first.rest.entry("raised_as").or_insert(json!(own));
            }
            continue;
        }
        f.rest.remove("status");
        f.rest.insert("lens".into(), by.clone());
        f.rest.insert("found_by".into(), json!([by]));
        review.raised.push(f);
    }
    Ok(())
}

fn late(wait: Duration) -> String {
    format!("no answer {} s after the main review", wait.as_secs())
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
