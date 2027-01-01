//! The machine contract (docs/cli-contract.md): one `{ok, data, meta}`
//! envelope on stdout, or one `{ok: false, error, meta}` on stderr, the
//! exit-code table and the two renderers.

use std::io::{IsTerminal, Write};

use chaperone_core::cursor::Page;
use chaperone_core::github::is_limit;
use chaperone_core::ledger::{LedgerError, Refusal, SCHEMA_VERSION};
use chaperone_core::queue::LaneCounts;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Command, CommandFactory};
use serde::Serialize;
use serde_json::{Value, json};

use crate::cli::{Cli, Format};

#[derive(Debug)]
pub enum Outcome {
    One(Value),
    Page(Page<Value>),
    /// Text for a person, one row a line, in no envelope.
    Lines(Vec<String>),
    /// Already on stdout (`write_text`).
    Written,
}

/// `schema_version` is the ledger's `user_version`: every command but
/// `migrate` runs only on a file at this binary's version. Chaperone has no
/// mirrors: `lanes` and `issues` set `source_freshness`, and `inbox`, `queue list` and
/// `stats --daily` when they read another machine.
#[derive(Debug, Clone, Serialize)]
pub struct Meta {
    pub cli_version: &'static str,
    pub schema_version: i64,
    pub source_freshness: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<PageMeta>,
    /// `queue list`'s, of this machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lanes: Option<LaneCounts>,
}

impl Default for Meta {
    fn default() -> Self {
        Meta {
            cli_version: env!("CARGO_PKG_VERSION"),
            schema_version: SCHEMA_VERSION,
            source_freshness: None,
            dry_run: None,
            page: None,
            lanes: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PageMeta {
    pub count: usize,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

#[derive(Debug)]
pub enum CliError {
    Refused(Refusal),
    Ledger(LedgerError),
    Usage {
        message: String,
        kind: String,
        help: String,
    },
    ReadOnly(&'static str),
    Internal(String),
    /// Another CLI's failure as this one reports it: `daisy-cli reviews get`
    /// or another machine's chaperone.
    Passed(ErrorBody),
    /// `doctor`'s mismatches, each `{file, line, kind, message}`.
    Drift(Vec<Value>),
}

/// A profile read's: the caller's input, or this side's failure.
impl From<crate::worktree::Error> for CliError {
    fn from(e: crate::worktree::Error) -> Self {
        match e {
            crate::worktree::Error::Invalid(why) => Refusal::InvalidInput(why).into(),
            crate::worktree::Error::Internal(why) => CliError::Internal(why),
        }
    }
}

impl From<Refusal> for CliError {
    fn from(r: Refusal) -> Self {
        CliError::Refused(r)
    }
}

impl From<LedgerError> for CliError {
    fn from(e: LedgerError) -> Self {
        CliError::Ledger(e)
    }
}

impl CliError {
    /// A clap parse failure. Help and version never reach here.
    pub fn from_clap(e: &clap::Error) -> CliError {
        let help = e.to_string();
        let said = help
            .lines()
            .take_while(|l| !l.starts_with("Usage:") && !l.starts_with("For more information"))
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("tip: to pass "));
        let mut message = said.collect::<Vec<_>>().join(" ");
        if !message.contains(" tip: ")
            && let Some(valid) = nearest(e)
        {
            message = format!("{message}: {valid}");
        }
        CliError::Usage {
            message: message.trim_start_matches("error: ").to_string(),
            kind: format!("{:?}", e.kind()),
            help,
        }
    }
}

fn nearest(e: &clap::Error) -> Option<String> {
    let typed = match e.kind() {
        ErrorKind::InvalidSubcommand => ContextKind::InvalidSubcommand,
        ErrorKind::UnknownArgument => ContextKind::InvalidArg,
        ErrorKind::ValueValidation => ContextKind::InvalidValue,
        _ => return None,
    };
    let Some(ContextValue::String(typed)) = e.get(typed) else {
        return None;
    };
    let mut root = Cli::command();
    root.build();
    let mut path = vec![&root];
    for arg in std::env::args_os().skip(1) {
        path.extend(path[path.len() - 1].find_subcommand(arg));
    }
    let here = path.pop()?;
    let name = |c: &Command| c.get_bin_name().unwrap_or(c.get_name()).to_string();
    if let Some(meant) = path.iter().rev().find_map(|c| c.find_subcommand(typed)) {
        return Some(format!("there is `{}`", name(meant)));
    }
    if e.kind() == ErrorKind::ValueValidation {
        return None;
    }
    let commands = here.get_subcommands().filter(|c| !c.is_hide_set());
    let commands: Vec<_> = commands.map(|c| c.get_name().to_string()).collect();
    let flags = here.get_arguments().filter(|a| !a.is_hide_set());
    let flags = flags.filter_map(|a| Some(format!("--{}", a.get_long()?)));
    let valid = match typed.starts_with('-') || commands.is_empty() {
        true => flags.collect(),
        false => commands,
    };
    Some(format!("`{}` takes {}", name(here), valid.join(", ")))
}

/// The contract's error codes.
pub const CODES: &[&str] = &[
    "not_found",
    "invalid_input",
    "busy",
    "conflict",
    "schema_mismatch",
    "usage",
    "db",
    "internal",
    "runtime_unavailable",
    "read_only",
    "gate_denied",
    "pipeline_unknown",
    "drift",
];

#[derive(Clone, Debug, Serialize)]
pub struct ErrorBody {
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

fn body(code: &'static str, message: String, details: Option<Value>) -> ErrorBody {
    ErrorBody {
        code,
        message,
        retryable: false,
        details,
    }
}

/// What passes a denied gate, by a fact it read: the first row whose prefix
/// one of its fact paths has. `{work}` is the lane's id.
const HINTS: &[(&str, &str)] = &[
    (
        "commit.uncounted_files",
        "`chaperone verify --work {work}` when it has not run on this commit; else name each \
         uncounted file in the base profile's `[assets]`, or remove it",
    ),
    (
        "findings.open_blocking",
        "fix each finding `chaperone finding list --work {work}` shows with `blocks` true and \
         commit, then `chaperone verify --work {work}`, which says what becomes of one the lane \
         cannot fix",
    ),
    (
        "findings.open_risks",
        "`chaperone verify --work {work}` lists each risk still open and says who decides one no \
         recheck is left for",
    ),
    (
        "smoke.",
        "`chaperone verify --work {work} --smoke <script>`, without `--smoke` where the base \
         profile declares `[smoke]`",
    ),
    (
        "pr_review.unlabelled",
        "`chaperone finding label <event> <key> --outcome <outcome> --reason <why>` for each \
         `pr_review` finding `chaperone finding list --work {work}` shows with no `outcome`",
    ),
    (
        "pr.merged",
        "PR not merged yet: hand off `review`, done comes after the merge, which `chaperone work \
         merged {work} --pr <owner/repo#N>` records; no code changed: `chaperone check run diff \
         --work {work}`, then done again with that commit as `commit`; work dropped: `chaperone \
         work cancel {work} --reason <why>`; code with no PR: `chaperone verify --work {work}`",
    ),
    (
        "review.second",
        "`chaperone verify --work {work}`, which has a second model review a high-risk change and \
         says what to ask the owner when none answers",
    ),
    ("review.", "`chaperone verify --work {work}`"),
    (
        "tidy.",
        "`chaperone verify --work {work}`, which lists each comment and doc line to fix or to keep \
         with a reason",
    ),
    (
        "findings.open_wording",
        "fix each comment or doc finding `chaperone verify --work {work}` lists as `nits`, or keep \
         it: `chaperone finding label <event> <key> --outcome fixed|wrong|intentional --reason <why>`",
    ),
    (
        "captures.due",
        "`chaperone work captures {work} <file>` with captures of the UI change, or the screens \
         another machine is to show, or `--none \"<why>\"` (its --help has the form), then `chaperone verify --work {work}`",
    ),
    ("tests.", "`chaperone verify --work {work}`"),
    ("verdict.", "`chaperone verify --work {work}`"),
];

fn hint(fact_paths: &[String], work: Option<i64>) -> Option<String> {
    let (_, hint) = HINTS
        .iter()
        .find(|(prefix, _)| fact_paths.iter().any(|p| p.starts_with(prefix)))?;
    let work = work.map_or("<id>".into(), |id| id.to_string());
    Some(hint.replace("{work}", &work))
}

impl ErrorBody {
    pub fn from_cli(e: &CliError) -> ErrorBody {
        let mut found = match e {
            CliError::Refused(r) => match r {
                Refusal::InvalidInput(_) => body("invalid_input", r.to_string(), None),
                Refusal::NotFound { entity, id } => body(
                    "not_found",
                    r.to_string(),
                    Some(json!({ "entity": entity, "id": id })),
                ),
                Refusal::NotFoundRef { entity, reference } => body(
                    "not_found",
                    r.to_string(),
                    Some(json!({ "entity": entity, "reference": reference })),
                ),
                Refusal::Conflict { entity, .. } => {
                    body("conflict", r.to_string(), Some(json!({ "entity": entity })))
                }
                Refusal::LeaseHeld { by, until } => body(
                    "conflict",
                    r.to_string(),
                    Some(json!({ "by": by, "until": until })),
                ),
                Refusal::PipelineUnknown {
                    pipeline_id,
                    pipeline_hash,
                } => body(
                    "pipeline_unknown",
                    r.to_string(),
                    Some(json!({ "pipeline_id": pipeline_id, "pipeline_hash": pipeline_hash })),
                ),
                Refusal::GateDenied {
                    work,
                    transition,
                    gate,
                    fact_paths,
                } => {
                    let hint = hint(fact_paths, *work);
                    let message = match &hint {
                        Some(hint) => format!("{r}. To pass it: {hint}"),
                        None => r.to_string(),
                    };
                    body(
                        "gate_denied",
                        message,
                        Some(json!({
                            "transition": transition, "gate": gate, "fact_paths": fact_paths,
                            "hint": hint
                        })),
                    )
                }
            },
            CliError::Ledger(l) => {
                let mismatch = |found: Value, hint: &str| {
                    body(
                        "schema_mismatch",
                        l.to_string(),
                        Some(json!({ "found": found, "supported": SCHEMA_VERSION, "hint": hint })),
                    )
                };
                match l {
                    LedgerError::SchemaMismatch { found, supported } => mismatch(
                        json!(found),
                        if found > supported {
                            "update chaperone"
                        } else {
                            "run `chaperone migrate`"
                        },
                    ),
                    LedgerError::Missing(_) => mismatch(json!(0), "run `chaperone migrate`"),
                    LedgerError::NotALedger(_) => {
                        mismatch(Value::Null, "not a Chaperone ledger; check --db")
                    }
                    LedgerError::Sqlite(e)
                        if matches!(
                            e.sqlite_error_code(),
                            Some(
                                rusqlite::ErrorCode::DatabaseBusy
                                    | rusqlite::ErrorCode::DatabaseLocked
                            )
                        ) =>
                    {
                        ErrorBody {
                            retryable: true,
                            ..body("busy", l.to_string(), None)
                        }
                    }
                    LedgerError::Sqlite(_) => body("db", l.to_string(), None),
                    LedgerError::Io(_) => body("internal", l.to_string(), None),
                }
            }
            CliError::Usage {
                message,
                kind,
                help,
            } => body(
                "usage",
                message.clone(),
                Some(json!({ "kind": kind, "help": help })),
            ),
            CliError::ReadOnly(command) => {
                // Cancel is daisy's one destructive work command.
                let (mutability, writes) = if *command == "work cancel" {
                    ("destructive", "writes (destructive)")
                } else {
                    ("write", "writes")
                };
                body(
                    "read_only",
                    format!(
                        "chaperone is read-only here (DAISY_CLI_READONLY=1): `{command}` {writes}"
                    ),
                    Some(json!({ "command": command, "mutability": mutability })),
                )
            }
            CliError::Internal(m) => body("internal", m.clone(), None),
            CliError::Passed(b) => b.clone(),
            CliError::Drift(findings) => body(
                "drift",
                format!("{} findings, each with what is wrong", findings.len()),
                Some(json!({ "findings": findings })),
            ),
        };
        found.retryable |= is_limit(&found.message);
        found
    }
}

pub fn exit_code(e: &CliError) -> i32 {
    match ErrorBody::from_cli(e).code {
        "usage" => 2,
        "schema_mismatch" => 3,
        "conflict" => 4,
        "runtime_unavailable" => 5,
        _ => 1,
    }
}

pub fn render_ok(outcome: &Outcome, meta: &Meta, format: Format) -> String {
    let (data, lines, page) = match outcome {
        Outcome::Written => return String::new(),
        Outcome::Lines(lines) => return lines.join("\n") + "\n",
        Outcome::One(v) => (
            v.clone(),
            vec![v],
            PageMeta {
                count: 1,
                next_cursor: None,
                has_more: false,
            },
        ),
        Outcome::Page(p) => (
            json!({ "items": p.items, "next_cursor": p.next_cursor, "has_more": p.has_more }),
            p.items.iter().collect(),
            PageMeta {
                count: p.items.len(),
                next_cursor: p.next_cursor.clone(),
                has_more: p.has_more,
            },
        ),
    };
    match format {
        Format::Json => {
            let env = json!({ "ok": true, "data": data, "meta": meta });
            serde_json::to_string_pretty(&env).unwrap_or_default() + "\n"
        }
        Format::Jsonl => {
            let mut out = String::new();
            for line in lines {
                out += &serde_json::to_string(line).unwrap_or_default();
                out.push('\n');
            }
            out + &jsonl_end(meta, page)
        }
    }
}

/// The jsonl closing line: meta with its page.
fn jsonl_end(meta: &Meta, page: PageMeta) -> String {
    let meta = Meta {
        page: Some(page),
        ..meta.clone()
    };
    serde_json::to_string(&json!({ "ok": true, "meta": meta })).unwrap_or_default() + "\n"
}

/// `text` on stdout as it is; on a terminal, control characters but newline
/// and tab escaped, so a stored escape sequence cannot change what is shown.
pub fn write_text(text: &str) -> Outcome {
    let mut out = std::io::stdout().lock();
    let shown = |c: char| match c {
        '\n' | '\t' => c.to_string(),
        c if c.is_control() => c.escape_unicode().to_string(),
        c => c.to_string(),
    };
    let _ = if out.is_terminal() {
        let text: String = text.chars().map(shown).collect();
        out.write_all(text.as_bytes())
    } else {
        out.write_all(text.as_bytes())
    };
    Outcome::Written
}

pub fn render_err(err: &CliError, meta: &Meta) -> String {
    let env = json!({ "ok": false, "error": ErrorBody::from_cli(err), "meta": meta });
    serde_json::to_string_pretty(&env).unwrap_or_default() + "\n"
}
