use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use chaperone_core::ledger::Ledger;
use chaperone_core::stats::{TIMES, median};
use serde_json::{Value, json};

use crate::counts;
use crate::machines::{Machines, READ_TIMEOUT};
use crate::output::{self, CliError, ErrorBody, Outcome};
use crate::space;

const SHOWN: usize = 5;
const WIDTH: usize = 110;
const NAMES: [&str; 7] = [
    "in the queue",
    "building",
    "first verify to ready",
    "ready to merged",
    "longest silence",
    "`slot run` waited",
    "`slot run` ran",
];
const LISTS: [&str; 5] = [
    "lanes",
    "silent_lanes",
    "many_rounds",
    "failed_starts",
    "ended_orchestrators",
];
const FEWEST_DAYS: usize = 3;
const WORSE_BY: f64 = 1.25;

type LeastRiseToBeWorse = Option<f64>;
type Number = (&'static str, LeastRiseToBeWorse);
const COUNTS: [Number; 8] = [
    ("lanes", None),
    ("silent_lanes", Some(1.0)),
    ("many_rounds", Some(1.0)),
    ("failed_starts", Some(1.0)),
    ("ended_orchestrators", Some(1.0)),
    ("extra_reviewers", None),
    ("refused", Some(1.0)),
    ("slow_commands", Some(1.0)),
];
const BASE_MERGES: [Number; 2] = [("mean", Some(0.5)), ("most", Some(2.0))];
const TIME: [Number; 2] = [("median", Some(5.0)), ("worst", Some(5.0))];
type RowIds = &'static [&'static str];
const LISTS_WITH_NUMBERS: [(&str, RowIds, &[Number]); 3] = [
    (
        "extra_reviewers",
        &["reviewer"],
        &[
            ("runs", None),
            ("unanswered", Some(1.0)),
            ("findings", None),
            ("confirmed", None),
            ("median_min", Some(5.0)),
            ("worst_min", Some(5.0)),
        ],
    ),
    (
        "refused",
        &["command", "reason", "code"],
        &[("count", Some(5.0))],
    ),
    (
        "slow_commands",
        &["command"],
        &[
            ("longest_ms", Some(5000.0)),
            ("count", Some(5.0)),
            ("total_ms", None),
        ],
    ),
];

pub fn own_days(ledger: &Ledger, db: &Path, ends: &[String]) -> Result<Vec<Value>, CliError> {
    let mut days = ledger.day_reports(ends)??;
    for (day, pair) in days.iter_mut().zip(ends.windows(2)) {
        let mut commands = counts::between(db, &pair[0], &pair[1]);
        for (name, value) in commands.as_object_mut().into_iter().flatten() {
            day[name] = value.take();
        }
    }
    Ok(days)
}

pub fn run(ledger: &Ledger, db: &Path, day: Option<&str>, text: bool) -> Result<Outcome, CliError> {
    let machines = Machines::load(db)?;
    let (name, ends) = ledger.report_ends(day)??;
    let others = machines.ask_unkept(
        &["report".into(), format!("--ends={}", ends.join(","))],
        READ_TIMEOUT,
    );
    let mut read = vec![(machines.machine.clone(), own_days(ledger, db, &ends)?)];
    let on = |machine: &str, mut space: Value| {
        space["machine"] = json!(machine);
        space
    };
    let mut spaces = vec![on(&machines.machine, space::read(ledger, db))];
    let mut not_read = Vec::new();
    for (machine, answer) in others {
        let old = format!("{machine}: its chaperone has no such report: update chaperone there");
        let stopped = |_| Err(CliError::Internal(format!("{machine}: the read stopped")));
        let why = match answer.join().unwrap_or_else(stopped) {
            Ok(mut answer) => match answer["days"].take() {
                Value::Array(days)
                    if days.len() == ends.len() - 1
                        && days.iter().all(|d| d["lanes"].is_array()) =>
                {
                    spaces.push(on(&machine, answer["space"].take()));
                    read.push((machine, days));
                    continue;
                }
                _ => old,
            },
            Err(e) => match ErrorBody::from_cli(&e) {
                e if e.code == "usage" => old,
                e => e.message,
            },
        };
        not_read.push(json!({"machine": machine, "why": why}));
    }

    let of_day = |n: usize| {
        let each = read.iter_mut().map(|(m, days)| (&**m, days[n].take()));
        over_machines(each.collect())
    };
    let mut earlier: Vec<Value> = (0..ends.len() - 1).map(of_day).collect();
    let mut report = earlier.pop().unwrap_or_default();
    compare_all(&mut report, &mut earlier);
    report.as_object_mut().map(|r| r.remove("counted"));
    report["day"] = json!(name);
    report["machines"] = read.iter().map(|(m, _)| m.as_str()).collect();
    report["not_read"] = json!(not_read);
    report["space"] = json!(spaces);
    Ok(match text {
        true => output::write_text(&page(&report)),
        false => Outcome::One(report),
    })
}

fn over_machines(mut each: Vec<(&str, Value)>) -> Value {
    let mut day = json!({"start": each[0].1["start"], "end": each[0].1["end"]});
    for list in LISTS {
        let mut rows = Vec::new();
        for (machine, of) in &mut each {
            for row in of[list].as_array_mut().into_iter().flatten() {
                row["machine"] = json!(machine);
                rows.push(row.take());
            }
        }
        let most = |r: &Value| {
            let of = ["minutes", "review_rounds", "send_back_rounds"].iter();
            of.filter_map(|n| r[n].as_f64()).fold(0.0, f64::max)
        };
        rows.sort_by(|a, b| {
            let first = most(b).total_cmp(&most(a));
            first.then_with(|| a["at"].as_str().cmp(&b["at"].as_str()))
        });
        day[list] = json!(rows);
    }
    for t in TIMES {
        day["times"][t] = time(day["lanes"].as_array().map_or(&[], Vec::as_slice), t);
    }

    day["base_merges"] = base_merges(day["lanes"].as_array().map_or(&[], Vec::as_slice));

    let counted = each.iter().filter(|(_, of)| of["refused"].is_array());
    let counted = counted.map(|(machine, of)| json!([machine, of["commands_note"]]));
    day["counted"] = counted.collect();
    let several = each.len() > 1;
    let notes = each.iter().filter_map(|(machine, of)| {
        let note = of["commands_note"].as_str()?;
        Some(if several {
            format!("{machine}: {note}")
        } else {
            note.into()
        })
    });
    let notes: Vec<String> = notes.collect();
    day["commands_note"] = json!((!notes.is_empty()).then(|| notes.join("; ")));
    for (list, ids, _) in LISTS_WITH_NUMBERS {
        let lists = each
            .iter_mut()
            .filter_map(|(_, of)| of[list].as_array_mut());
        let lists: Vec<Vec<Value>> = lists.map(std::mem::take).collect();
        day[list] = json!((!lists.is_empty()).then(|| summed(lists, ids)));
    }
    let most_first = |rows: &mut Value, by: &str| {
        if let Some(rows) = rows.as_array_mut() {
            rows.sort_by_key(|r| std::cmp::Reverse(r[by].as_u64()));
        }
    };
    most_first(&mut day["refused"], "count");
    most_first(&mut day["slow_commands"], "longest_ms");
    for r in day["extra_reviewers"].as_array_mut().into_iter().flatten() {
        let took: Vec<f64> = serde_json::from_value(r["took_min"].take()).unwrap_or_default();
        let runs = r["runs"].as_u64().unwrap_or_default();
        r["unanswered"] = json!(runs.saturating_sub(r["answered"].as_u64().unwrap_or_default()));
        r["worst_min"] = json!(took.iter().copied().reduce(f64::max));
        r["median_min"] = median(took);
        r.as_object_mut().map(|r| r.remove("took_min"));
    }
    day["counts"] = COUNTS
        .iter()
        .map(|(list, _)| (list.to_string(), json!(day[*list].as_array().map(Vec::len))))
        .collect();
    day
}

fn summed(lists: Vec<Vec<Value>>, ids: &[&str]) -> Vec<Value> {
    let mut sums: BTreeMap<Vec<String>, Value> = BTreeMap::new();
    for mut row in lists.into_iter().flatten() {
        let key = ids.iter().map(|id| row[id].to_string()).collect();
        let Some(sum) = sums.get_mut(&key) else {
            sums.insert(key, row);
            continue;
        };
        for (name, value) in row.as_object_mut().into_iter().flatten() {
            let sum = &mut sum[name];
            if let (Some(all), Some(more)) = (sum.as_array_mut(), value.as_array_mut()) {
                all.append(more);
            } else if let (Some(a), Some(b)) = (sum.as_u64(), value.as_u64()) {
                *sum = json!(if name == "longest_ms" {
                    a.max(b)
                } else {
                    a + b
                });
            }
        }
    }
    sums.into_values().collect()
}

fn time(merged: &[Value], name: &str) -> Value {
    let known = merged.iter().filter_map(|l| Some((l[name].as_f64()?, l)));
    let known: Vec<(f64, &Value)> = known.collect();
    let worst = known.iter().max_by(|a, b| a.0.total_cmp(&b.0));
    json!({
        "known": known.len(),
        "median": median(known.iter().map(|k| k.0).collect()),
        "worst": worst.map(|w| w.0),
        "worst_lane": worst.map(|(_, l)| {
            json!({"work_id": l["work_id"], "key": l["key"], "machine": l["machine"]})
        }),
    })
}

fn base_merges(merged: &[Value]) -> Value {
    let known: Vec<u64> = (merged.iter())
        .filter_map(|l| l["base_merges"].as_u64())
        .collect();
    let mean = known.iter().sum::<u64>() as f64 / known.len() as f64;
    json!({
        "known": known.len(),
        "mean": (!known.is_empty()).then(|| (mean * 100.0).round() / 100.0),
        "most": known.iter().max(),
    })
}

fn compare_all(report: &mut Value, earlier: &mut [Value]) {
    let counted = report["counted"].take();
    for day in &mut *earlier {
        let same_machines_all_day = day["counted"] == counted;
        if !same_machines_all_day {
            for list in ["refused", "slow_commands"] {
                day[list] = Value::Null;
                day["counts"][list] = Value::Null;
            }
        }
    }
    compare(&mut report["counts"], &COUNTS, earlier, |d| {
        d["counts"].clone()
    });
    compare(&mut report["base_merges"], &BASE_MERGES, earlier, |d| {
        d["base_merges"].clone()
    });
    for t in TIMES {
        compare(&mut report["times"][t], &TIME, earlier, |d| {
            d["times"][t].clone()
        });
    }
    for (list, ids, numbers) in LISTS_WITH_NUMBERS {
        for row in report[list].as_array_mut().into_iter().flatten() {
            let id: Vec<Value> = ids.iter().map(|id| row[id].clone()).collect();
            compare(row, numbers, earlier, |d| {
                let Some(rows) = d[list].as_array() else {
                    return Value::Null;
                };
                let same = |r: &&Value| ids.iter().zip(&id).all(|(name, id)| r[name] == *id);
                let none = json!({"runs": 0, "unanswered": 0, "findings": 0, "confirmed": 0,
                    "count": 0, "total_ms": 0});
                rows.iter().find(same).cloned().unwrap_or(none)
            });
        }
    }
}

fn compare(
    now: &mut Value,
    numbers: &[Number],
    earlier: &[Value],
    same_of: impl Fn(&Value) -> Value,
) {
    let days = earlier
        .iter()
        .map(|d| (d["counts"]["lanes"] != 0, same_of(d)));
    let days: Vec<(bool, Value)> = days.collect();
    let compared = numbers.iter().map(|(name, least)| {
        let day_before = days.last().and_then(|(_, d)| d[name].as_f64());
        let week = days.iter().filter(|(merged, _)| *merged);
        let week: Vec<f64> = week.filter_map(|(_, d)| d[name].as_f64()).collect();
        let known = week.len();
        let week = if known < FEWEST_DAYS {
            Value::Null
        } else {
            median(week)
        };
        let most = day_before.into_iter().chain(week.as_f64()).reduce(f64::max);
        let worse = now[name].as_f64().zip(most).zip(*least);
        let worse =
            worse.is_some_and(|((now, most), least)| now >= most * WORSE_BY && now - most >= least);
        let compared = json!({"day_before": day_before, "week_median": week, "week_days": known,
            "worse": worse});
        (name.to_string(), compared)
    });
    now["compared"] = compared.collect();
}

fn page(r: &Value) -> String {
    let mut out = format!(
        "{}, midnight to midnight here ({} to {})\n",
        said(&r["day"]),
        said(&r["start"]),
        said(&r["end"])
    );
    let machines = r["machines"].as_array().into_iter().flatten().map(said);
    let machines: Vec<&str> = machines.collect();
    let not_read = r["not_read"].as_array().map_or(&[][..], Vec::as_slice);
    if machines.len() + not_read.len() > 1 {
        let _ = writeln!(out, "Machines: {}", machines.join(", "));
    }
    for m in not_read {
        let _ = writeln!(out, "NOT READ, in no number here: {}", said(&m["why"]));
    }
    disks(&mut out, r);
    let _ = write!(
        out,
        "Each number: that day (the day before, the median of the seven days before).\n\
         too few: under {FEWEST_DAYS} of the seven known, days with no merge left out. \
         ! WORSE: well above both.\n\nMerged lanes: {}\n",
        number(&r["counts"], "lanes")
    );
    let merged = &r["counts"]["lanes"];
    for (key, name) in TIMES.iter().zip(NAMES) {
        let t = &r["times"][key];
        let worst = match t["worst_lane"].is_null() {
            true => String::new(),
            false => format!("{}  ", lane(r, &t["worst_lane"])),
        };
        let _ = writeln!(
            out,
            "  {name:<22}median {:<32} worst {:<32} {worst}({} of {merged} known)",
            number(t, "median"),
            number(t, "worst"),
            t["known"],
        );
    }
    let merges = &r["base_merges"];
    let _ = writeln!(
        out,
        "  merges of the base    a lane {:<32} most {:<33} ({} of {merged} known)",
        number(merges, "mean"),
        number(merges, "most"),
        merges["known"],
    );
    section(
        &mut out,
        "Silent lanes, 30 minutes or more",
        r,
        "silent_lanes",
        |l| {
            let still = if l["still"] == true {
                ", not over by then"
            } else {
                ""
            };
            format!(
                "{:<8} {}  since {}{still}",
                mins(&l["minutes"]),
                lane(r, l),
                local(&l["since"])
            )
        },
    );
    section(
        &mut out,
        "Lanes with 3 rounds or more",
        r,
        "many_rounds",
        |l| {
            let (reviews, backs) = (&l["review_rounds"], &l["send_back_rounds"]);
            format!(
                "{}  {reviews} review rounds, {backs} send-backs",
                lane(r, l)
            )
        },
    );
    section(&mut out, "Failed starts", r, "failed_starts", |f| {
        let key = f["key"].as_str().unwrap_or("any lane");
        let on = machine_prefix(r, f);
        cut(&format!(
            "{}  {on}{key}: {}",
            local(&f["at"]),
            said(&f["why"])
        ))
    });
    section(
        &mut out,
        "Ended orchestrators",
        r,
        "ended_orchestrators",
        |o| {
            let (at, on) = (local(&o["at"]), machine_prefix(r, o));
            cut(&format!(
                "{at}  {on}{}: {}",
                said(&o["repo"]),
                said(&o["why"])
            ))
        },
    );
    section(&mut out, "Extra reviewers", r, "extra_reviewers", |e| {
        let n = |name| number(e, name);
        format!(
            "{}  unanswered {} of {} runs\n      findings {}, confirmed {}, median {}, worst {}",
            said(&e["reviewer"]),
            n("unanswered"),
            n("runs"),
            n("findings"),
            n("confirmed"),
            n("median_min"),
            n("worst_min")
        )
    });
    section(&mut out, "Refused commands", r, "refused", |c| {
        let command = c["command"].as_str().filter(|c| !c.is_empty());
        let command = command.unwrap_or("(no command)");
        cut(&format!(
            "{} x {command}: {}",
            number(c, "count"),
            said(&c["reason"])
        ))
    });
    section(&mut out, "Slowest commands", r, "slow_commands", |c| {
        format!(
            "{}  {}, {} slow, {} in all",
            number(c, "longest_ms"),
            said(&c["command"]),
            number(c, "count"),
            number(c, "total_ms")
        )
    });
    if let Some(note) = r["commands_note"].as_str() {
        let _ = writeln!(out, "\nRefused and slow commands: {note}");
    }
    out
}

fn disks(out: &mut String, r: &Value) {
    let gb = |v: &Value| match v.as_f64() {
        Some(gb) => format!("{gb} GB"),
        None => "not known".into(),
    };
    let _ = writeln!(out, "\nDisk, now:");
    for s in r["space"].as_array().into_iter().flatten() {
        let full = match s["full_pct"].as_u64() {
            Some(pct) => format!("{pct} % full, {} free", gb(&s["free_gb"])),
            None => "not known how full".into(),
        };
        let mark = if s["nearly_full"] == true {
            " ! NEARLY FULL"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "  {}: {full}{mark}; lanes' worktrees {}, check builds {}",
            said(&s["machine"]),
            gb(&s["worktrees_gb"]),
            gb(&s["builds_gb"])
        );
    }
    out.push('\n');
}

fn section(out: &mut String, title: &str, r: &Value, list: &str, line: impl Fn(&Value) -> String) {
    let Some(rows) = r[list].as_array() else {
        let _ = writeln!(out, "\n{title}: not known");
        return;
    };
    let _ = writeln!(out, "\n{title}: {}", number(&r["counts"], list));
    for row in rows.iter().take(SHOWN) {
        let _ = writeln!(out, "  {}", line(row));
    }
    if rows.len() > SHOWN {
        let _ = writeln!(out, "  and {} more", rows.len() - SHOWN);
    }
}

fn cut(line: &str) -> String {
    let line = line.lines().next().unwrap_or_default();
    let cut: String = line.chars().take(WIDTH).collect();
    let more = if cut.len() < line.len() { "..." } else { "" };
    format!("{cut}{more}")
}

fn number(of: &Value, name: &str) -> String {
    let show = |v: &Value| match v.as_f64() {
        None => "not known".into(),
        Some(ms) if name.ends_with("_ms") => format!("{:.1} s", ms / 1000.0),
        Some(_) if name.ends_with("_min") || matches!(name, "median" | "worst") => mins(v),
        Some(count) => count.to_string(),
    };
    let with = &of["compared"][name];
    let week = match with["week_median"].is_null() {
        true => "too few".into(),
        false => show(&with["week_median"]),
    };
    let mark = if with["worse"] == true {
        " ! WORSE"
    } else {
        ""
    };
    format!(
        "{} ({}, {week}){mark}",
        show(&of[name]),
        show(&with["day_before"])
    )
}

fn machine_prefix(r: &Value, row: &Value) -> String {
    match row["machine"] == r["machines"][0] {
        true => String::new(),
        false => format!("{}:", said(&row["machine"])),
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

fn lane(r: &Value, l: &Value) -> String {
    let key = l["key"].as_str().map(String::from);
    let key = key.unwrap_or_else(|| format!("lane {}", l["work_id"]));
    machine_prefix(r, l) + &key
}

fn mins(v: &Value) -> String {
    match v.as_f64().map(|m| m.round() as i64) {
        None => "not known".into(),
        Some(m @ ..60) => format!("{m}m"),
        Some(m) => format!("{}h {:02}m", m / 60, m % 60),
    }
}
