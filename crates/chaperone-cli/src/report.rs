use std::fmt::Write;
use std::path::Path;

use chaperone_core::ledger::Ledger;
use chaperone_core::stats::TIMES;
use serde_json::Value;

use crate::counts;
use crate::output::{self, CliError, Outcome};

const SHOWN: usize = 5;
const WIDTH: usize = 110;
const NAMES: [&str; 5] = [
    "in the queue",
    "building",
    "first verify to ready",
    "ready to merged",
    "longest silence",
];

pub fn run(ledger: &Ledger, db: &Path, day: Option<&str>, text: bool) -> Result<Outcome, CliError> {
    let mut report = ledger.day_report(day)??;
    let end = |name: &str| report[name].as_str().unwrap_or_default();
    let mut commands = counts::between(db, end("start"), end("end"));
    for (name, value) in commands.as_object_mut().into_iter().flatten() {
        report[name] = value.take();
    }
    Ok(match text {
        true => output::write_text(&page(&report)),
        false => Outcome::One(report),
    })
}

fn page(r: &Value) -> String {
    let merged = r["lanes"].as_array().map_or(0, Vec::len);
    let mut out = format!(
        "{}, midnight to midnight here ({} to {})\n\nMerged lanes: {merged}\n",
        said(&r["day"]),
        said(&r["start"]),
        said(&r["end"])
    );
    for (key, name) in TIMES.iter().zip(NAMES) {
        let t = &r["times"][key];
        let _ = write!(out, "  {name:<22}");
        let _ = match t["known"].as_u64() {
            Some(0) => writeln!(out, "not known"),
            known => writeln!(
                out,
                "median {:<8} worst {:<8} {}  ({} of {merged} known)",
                mins(&t["median"]),
                mins(&t["worst"]),
                lane(&t["worst_lane"]),
                known.unwrap_or_default(),
            ),
        };
    }
    section(
        &mut out,
        "Silent lanes, 30 minutes or more",
        &r["silent_lanes"],
        |l| {
            let still = if l["still"] == true {
                ", not over by then"
            } else {
                ""
            };
            format!(
                "{:<8} {}  since {}{still}",
                mins(&l["minutes"]),
                lane(l),
                local(&l["since"])
            )
        },
    );
    section(
        &mut out,
        "Lanes with 3 rounds or more",
        &r["many_rounds"],
        |l| {
            let (reviews, backs) = (&l["review_rounds"], &l["send_back_rounds"]);
            format!("{}  {reviews} review rounds, {backs} send-backs", lane(l))
        },
    );
    section(&mut out, "Failed starts", &r["failed_starts"], |f| {
        let key = f["key"].as_str().unwrap_or("any lane");
        format!("{}  {key}: {}", local(&f["at"]), said(&f["why"]))
    });
    section(
        &mut out,
        "Ended orchestrators",
        &r["ended_orchestrators"],
        |o| {
            format!(
                "{}  {}: {}",
                local(&o["at"]),
                said(&o["repo"]),
                said(&o["why"])
            )
        },
    );
    section(&mut out, "Extra reviewers", &r["extra_reviewers"], |e| {
        format!(
            "{}  answered {} of {}, {} findings, {} confirmed, median {}, worst {}",
            said(&e["reviewer"]),
            e["answered"],
            e["runs"],
            e["findings"],
            e["confirmed"],
            mins(&e["median_min"]),
            mins(&e["worst_min"])
        )
    });
    section(&mut out, "Refused commands", &r["refused"], |c| {
        let command = c["command"].as_str().filter(|c| !c.is_empty());
        let command = command.unwrap_or("(no command)");
        let count = c["count"].as_u64().unwrap_or_default();
        format!("{count:>4} x {command}: {}", said(&c["reason"]))
    });
    section(&mut out, "Slowest commands", &r["slow_commands"], |c| {
        let secs = |ms: &Value| ms.as_f64().unwrap_or_default() / 1000.0;
        let (longest, total) = (secs(&c["longest_ms"]), secs(&c["total_ms"]));
        let command = said(&c["command"]);
        format!(
            "{longest:.1} s  {command}, {} slow, {total:.1} s in all",
            c["count"]
        )
    });
    if let Some(note) = r["commands_note"].as_str() {
        let _ = writeln!(out, "\nRefused and slow commands: {note}");
    }
    out
}

fn section(out: &mut String, title: &str, rows: &Value, line: impl Fn(&Value) -> String) {
    let Some(rows) = rows.as_array() else {
        let _ = writeln!(out, "\n{title}: not known");
        return;
    };
    let _ = writeln!(out, "\n{title}: {}", rows.len());
    for row in rows.iter().take(SHOWN) {
        let line = line(row);
        let line = line.lines().next().unwrap_or_default();
        let cut: String = line.chars().take(WIDTH).collect();
        let more = if cut.len() < line.len() { "..." } else { "" };
        let _ = writeln!(out, "  {cut}{more}");
    }
    if rows.len() > SHOWN {
        let _ = writeln!(out, "  and {} more", rows.len() - SHOWN);
    }
}

fn said(v: &Value) -> &str {
    v.as_str().unwrap_or("not known")
}

fn local(at: &Value) -> String {
    let sql = "SELECT strftime('%m-%d %H:%M', ?1, 'localtime')";
    let clock = rusqlite::Connection::open_in_memory();
    let shown = clock.and_then(|c| c.query_row(sql, [said(at)], |r| r.get(0)));
    shown.unwrap_or_else(|_| said(at).into())
}

fn lane(l: &Value) -> String {
    let key = l["key"].as_str().map(String::from);
    key.unwrap_or_else(|| format!("lane {}", l["work_id"]))
}

fn mins(v: &Value) -> String {
    match v.as_f64().map(|m| m.round() as i64) {
        None => "not known".into(),
        Some(m @ ..60) => format!("{m}m"),
        Some(m) => format!("{}h {:02}m", m / 60, m % 60),
    }
}
