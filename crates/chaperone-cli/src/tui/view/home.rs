//! Home (#753): the day in four numbers, one item that needs the owner, and who works on what.

use super::*;
use crate::tui::data::seconds_since;
use crate::tui::theme::{SQUARES, dots, large};

/// From this height the parts of Home have an empty line between them.
const ROOMY: u16 = 28;
/// The lines a part of the item may take before it is cut; its page has all of it.
const PART_LINES: usize = 3;
/// The lanes the item leaves room for, but one when what a yes does needs the lines.
const LEAST_LANES: usize = 3;
/// Older than two readings of the numbers, in seconds.
const OLD: i64 = 90;

fn take(area: &mut Rect, height: u16) -> Rect {
    let top = Rect {
        height: height.min(area.height),
        ..*area
    };
    area.y += top.height;
    area.height -= top.height;
    top
}

struct Number {
    name: &'static str,
    value: Option<String>,
    says: String,
    color: Color,
}

impl Ui<'_> {
    pub(super) fn home(&mut self, app: &App, mut area: Rect) -> usize {
        let gap = u16::from(area.height >= ROOMY);
        let numbers = take(&mut area, 5);
        self.numbers(app, numbers);
        take(&mut area, gap);
        let squares = take(&mut area, 2);
        self.squares(app, squares);
        if app.data.is_none() {
            self.middle(area, &reading(app));
            return 0;
        }
        let width = usize::from(area.width).saturating_sub(4);
        let item = app
            .needs()
            .first()
            .map_or(1, |row| self.need(app, row, width, 1).len() + 1);
        // Beside the item, a lane, the heads of both parts and what is between them.
        let spare = usize::from(area.height.saturating_sub(3 + 3 * gap)).saturating_sub(item);
        let (sign, says) = foot(app, width, spare.clamp(1, 3));
        let style = match sign {
            " " => self.theme.grey(),
            _ => Style::new(),
        };
        let height = (says.len() as u16).min(area.height);
        area.height -= height;
        let below = Rect {
            y: area.bottom(),
            height,
            ..area
        };
        for ((n, text), row) in says.into_iter().enumerate().zip(below.rows()) {
            let sign = if n == 0 { sign } else { " " };
            let sign = format!(" {sign} ").fg(BAD);
            self.line(row, vec![sign, Span::styled(text, style)]);
        }

        take(&mut area, gap);
        let most = area.height.saturating_sub(2 + 2 * gap);
        let used = self.needs(
            app,
            Rect {
                height: most,
                ..area
            },
        );
        take(&mut area, used + gap);
        area.height = area.height.saturating_sub(gap);
        self.at_work(app, area)
    }

    fn numbers(&mut self, app: &App, area: Rect) {
        let grey = self.theme.grey();
        let width = area.width / 4;
        for (at, number) in (0..).zip(numbers(app)) {
            let place = Rect {
                x: area.x + at * width + 1,
                width: width.saturating_sub(2),
                ..area
            };
            let digits = large(number.value.as_deref().unwrap_or("-"));
            let digits = digits.map(|line| Span::styled(line, BOLD.fg(number.color)));
            let [a, b, c] = digits;
            let says = cut(&number.says, place.width.into());
            let all = [
                Span::styled(number.name, grey),
                a,
                b,
                c,
                Span::styled(says, grey),
            ];
            for (span, row) in all.into_iter().zip(place.rows()) {
                self.line(row, vec![span]);
            }
        }
    }

    fn squares(&mut self, app: &App, area: Rect) {
        let today = &app.daily["total"]["today"]["now"];
        let merged = app.daily["prs"].as_array().into_iter().flatten();
        let merged = merged.filter(|p| str(p, "merged_at") >= str(today, "start"));
        let alone = merged.map(|p| p["stepped_in"].as_array().is_some_and(Vec::is_empty));
        let mut squares: Vec<Span> = alone.map(square).collect();
        let room = usize::from(area.width).saturating_sub(2);
        if squares.len() > room {
            squares.truncate(room.saturating_sub(1));
            squares.push("…".into());
        }
        let gap = if squares.len() * 2 > room { "" } else { " " };
        let mut row: Vec<Span> = vec![" ".into()];
        row.extend(squares.into_iter().flat_map(|s| [s, gap.into()]));

        let n = |k: &str| today[k]["value"].as_u64();
        let mut says: Vec<Span> = vec![" ".into()];
        match (n("merged"), n("without_owner")) {
            (Some(0), _) => says.push("Nothing merged yet today".into()),
            (Some(all), Some(alone)) => {
                says.extend([square(true), format!(" {alone} without you   ").into()]);
                if all > alone {
                    let stepped = format!(" {} you stepped in on", all - alone);
                    says.extend([square(false), stepped.into()]);
                }
            }
            _ if app.daily_error.is_none() => says.push("Reading the numbers".into()),
            _ => {}
        }
        let old = seconds_since(str(&app.daily, "now")).filter(|secs| *secs > OLD);
        let ago = old.map(|secs| format!(" as of {} ago", span(secs as u64)));
        says.extend(ago.map(Span::raw));
        if let Some(why) = &app.daily_error {
            says.extend([
                format!("  {WRONG} ").fg(BAD),
                clean(&format!("not read: {why}")).into(),
            ]);
        }
        for (spans, line) in [row, says].into_iter().zip(area.rows()) {
            self.line(line, spans);
        }
    }

    /// A part's name in a thin line, with what else there is to say at its end.
    fn part(&mut self, area: Rect, name: &str, says: &str) {
        let name = Span::styled(format!(" {name} "), BOLD);
        let says = if says.is_empty() {
            String::new()
        } else {
            format!(" {says} ")
        };
        let used = name.width() + Span::raw(&*says).width();
        let rule = "─".repeat(usize::from(area.width).saturating_sub(used));
        let rule = Span::styled(rule, self.theme.border());
        let says = Span::styled(says, self.theme.grey());
        self.line(area, vec![name, rule, says]);
    }

    /// Returns the lines it took.
    fn needs(&mut self, app: &App, mut area: Rect) -> u16 {
        let (needs, height) = (app.needs(), area.height);
        let more = match needs.len() {
            0 | 1 => String::new(),
            n => format!("{} more after this one", n - 1),
        };
        let head = take(&mut area, 1);
        self.part(head, "Needs you", &more);
        let bar = match app.selected() == 0 {
            true => BAR.fg(ACCENT),
            false => " ".into(),
        };
        let Some(row) = needs.first() else {
            let none = none_of(app, "Nothing needs you", "");
            let line = take(&mut area, 1);
            self.line(line, vec![bar, "  ".into(), none.into()]);
            self.hits.push((line, Act::Row(0)));
            return height - area.height;
        };
        let buttons = [
            (Act::Yes, "y", "yes"),
            (Act::No, "n", "no"),
            (Act::PutOff, "l", "later"),
        ];
        let buttons: Vec<_> = (buttons.into_iter()).filter(|b| app.offers(b.0)).collect();
        let room = usize::from(area.height).saturating_sub(1);
        let width = usize::from(area.width).saturating_sub(4);
        let most = (1..=PART_LINES).rev();
        let lanes = app.rows(Tab::Lanes).len().clamp(1, LEAST_LANES);
        let mut fits = most.map(|most| self.need(app, row, width, most));
        let mut text = fits.find(|text| text.len() + lanes <= room + 1);
        let text = text.get_or_insert_with(|| self.need(app, row, width, 1));
        if text.len() > room {
            text.truncate(room.saturating_sub(1));
            text.push("… more on its page".into());
        }
        let (symbol, style) = state(Some(row), None, app.frame);
        let place = take(&mut area, text.len() as u16);
        for ((n, line), at) in text.iter().enumerate().zip(place.rows()) {
            let symbol = if n == 0 { symbol } else { " " };
            let mut spans = vec![bar.clone(), Span::styled(symbol, style), " ".into()];
            spans.extend(line.spans.iter().cloned());
            self.line(at, spans);
        }
        self.hits.push((place, Act::Row(0)));
        let foot = take(&mut area, 1);
        self.line(foot, vec![bar]);
        let foot = Rect {
            x: foot.x + 3,
            width: foot.width.saturating_sub(3),
            ..foot
        };
        self.buttons(foot, &buttons);
        height - area.height
    }

    fn need(&self, app: &App, row: &Value, width: usize, most: usize) -> Vec<Line<'static>> {
        let Some(decide) = decide(row) else {
            return self.item(app, row, width);
        };
        let mut out = Prose::new(width);
        let asks = lines(&marked(app, row, &decide.asks), width, most);
        (out.0).extend(asks.into_iter().map(|l| Line::from(Span::styled(l, BOLD))));
        let there = on(app, str(row, "machine"));
        let order = str(row, "order");
        if !order.is_empty() {
            let order = lines(order, width.saturating_sub(LABEL), most);
            out.strong("Order", &order.join(" "));
        }
        for (label, text) in parts(&decide) {
            // The first line names the PR.
            if label == "Where" && most == 1 && !order.is_empty() {
                continue;
            }
            // Nobody presses `y` on half of what it does.
            let most = match label {
                "A yes" | "Advice" => most.max(2),
                _ => most,
            };
            let text = match label {
                "Where" => {
                    let key = str(row, "key");
                    let named = bot_run(key).map(|run| format!("{run} in {}", str(row, "repo")));
                    let text = named.map_or(text.into(), |named| text.replacen(key, &named, 1));
                    format!("{text}{there}")
                }
                _ => text.into(),
            };
            out.field(
                label,
                &lines(&text, width.saturating_sub(LABEL), most).join(" "),
            );
        }
        out.0
    }

    fn at_work(&mut self, app: &App, mut area: Rect) -> usize {
        let head = take(&mut area, 1);
        let rows = app.rows(Tab::Lanes);
        let room = usize::from(area.height);
        let hidden = match rows.len().saturating_sub(room) {
            0 => String::new(),
            n => format!("{n} more, "),
        };
        self.part(head, "Working now", &format!("{hidden}2 opens Lanes"));
        let selected = app.selected().checked_sub(1);
        if rows.is_empty() {
            let none = none_of(app, "No lane is running", ". 3, then n, sends work");
            let bar = selected.map_or(" ".into(), |_| BAR.fg(ACCENT));
            let line = take(&mut area, 1);
            self.line(line, vec![bar, "  ".into(), none.into()]);
            self.hit(line, Act::Row(1));
            return 0;
        }
        let mut top = app.top[Tab::Home as usize].min(rows.len().saturating_sub(room));
        if let (Some(at), false) = (selected, self.scrolled[Tab::Home as usize]) {
            top = top.min(at).max((at + 1).saturating_sub(room));
        }
        let width = usize::from(area.width);
        let widest = |text: &dyn Fn(&Value) -> String| {
            let widths = rows.iter().map(|r| Span::raw(text(r)).width());
            widths.max().unwrap_or(0) + 2
        };
        let key = widest(&|r| key_at(app, r)).min(width / 3);
        let ran = |r: &Value| lasted(str(r, "started_at"), None);
        let free = width.saturating_sub(3 + key + 7 + 6);
        let title = |r: &Value| marked(app, r, str(r, "title"));
        let does_w = widest(&|r| does(app, r));
        let title_w = share(free, widest(&title), does_w);
        let does_w = does_w.min(free - title_w);
        for ((at, row), place) in rows.iter().enumerate().skip(top).zip(area.rows()) {
            let waiting = lane_id(row).and_then(|l| app.waiting(l));
            let (symbol, style) = state(waiting, Some(row), app.frame);
            let on = selected == Some(at);
            let mut spans = vec![
                if on { BAR.fg(ACCENT) } else { " ".into() },
                Span::styled(symbol, style),
                " ".into(),
                fit(&title(row), title_w, 2, Style::new()),
                fit(
                    &numbered(&key_at(app, row), key.saturating_sub(2)),
                    key,
                    2,
                    self.theme.grey(),
                ),
            ];
            spans.extend(dots(step_at(str(row, "step"))));
            spans.push("  ".into());
            spans.push(fit(&does(app, row), does_w, 2, Style::new()));
            spans.push(format!("{:>5}", ran(row)).into());
            self.line(place, spans);
            if on {
                self.buf.set_style(place, self.theme.selected());
            }
            self.hit(place, Act::Row(at + 1));
        }
        top
    }
}

fn numbers(app: &App) -> [Number; 4] {
    let total = &app.daily["total"];
    let of = |period: &str, when: &str, k: &str| total[period][when][k]["value"].as_u64();
    let alone = |when: &str| {
        let merged = of("week", when, "merged").filter(|n| *n > 0)?;
        Some(of("week", when, "without_owner")? * 100 / merged)
    };
    let kept = || serde_json::from_value(app.daily["counts"].clone()).ok()?;
    let counts: Option<[usize; 2]> = app.counts().or_else(kept);
    let before = of("today", "before", "merged");
    let or_none = |says: Option<String>| says.unwrap_or_default();
    [
        Number {
            name: "merged today",
            value: of("today", "now", "merged").map(|n| n.to_string()),
            says: or_none(before.map(|n| format!("{n} by now yesterday"))),
            color: Color::Reset,
        },
        Number {
            name: "agents working",
            value: counts.map(|[working, _]| working.to_string()),
            says: free_places(app),
            color: Color::Reset,
        },
        Number {
            name: "need you",
            value: counts.map(|[_, needs]| needs.to_string()),
            says: waited(app),
            color: match counts {
                Some([_, needs]) if needs > 0 => NEEDS,
                _ => Color::Reset,
            },
        },
        Number {
            name: "merged without you",
            value: alone("now").map(|n| format!("{n}%")),
            says: match (alone("now"), alone("before")) {
                (None, _) if !total.is_null() => "none this week".into(),
                (_, before) => or_none(before.map(|n| format!("{n}% week before"))),
            },
            color: GOOD,
        },
    ]
}

fn free_places(app: &App) -> String {
    let queue = app.state(&app.machine);
    let Some(limit) = queue["limits"]["machine"].as_u64() else {
        return String::new();
    };
    let here = match app.machines.others().next() {
        Some(_) => " here",
        None => "",
    };
    match (limit as usize).saturating_sub(running(queue).0) {
        0 => format!("no place free{here}"),
        1 => format!("1 place free{here}"),
        n => format!("{n} places free{here}"),
    }
}

fn waited(app: &App) -> String {
    let asked = |r: &&Value| r["asked_at"].as_str().map(String::from);
    let since = |r: &&Value| asked(r).or_else(|| updated(app, r));
    // Whatever the filter, as the number above it.
    let mut needs = app.all(Tab::Inbox).iter().collect::<Vec<_>>();
    needs.retain(|r| needs_owner(r));
    match needs.iter().filter_map(since).min() {
        _ if app.data.is_none() => String::new(),
        Some(at) => format!("oldest waits {}", age(&at)),
        None if !needs.is_empty() => String::new(),
        None if app.read().values().all(|r| read_whole(r)) => "all clear".into(),
        None => format!("{WRONG} not all read"),
    }
}

fn updated(app: &App, row: &Value) -> Option<String> {
    let lane = app.lane(lane_id(row)?)?;
    lane["updated_at"].as_str().map(String::from)
}

/// `key` in at most `width`, cut before its number.
fn numbered(key: &str, width: usize) -> String {
    match key.rfind('#') {
        Some(at) if Span::raw(key).width() > width => {
            cut(&key[..at], width.saturating_sub(key.len() - at)) + &key[at..]
        }
        _ => key.into(),
    }
}

fn square(alone: bool) -> Span<'static> {
    match alone {
        true => SQUARES[0].fg(GOOD),
        false => SQUARES[1].fg(NEEDS),
    }
}

/// Which of plan, build, review, checks and merge a lane is at.
fn step_at(step: &str) -> usize {
    match step {
        "building" => 1,
        "checking" | "in review" => 2,
        "waiting for CI" => 3,
        "ready" => 4,
        "merged" | "done" => 5,
        _ => 0,
    }
}

fn does(app: &App, row: &Value) -> String {
    let waiting = lane_id(row).and_then(|l| app.waiting(l));
    match waiting.map(|w| (str(w, "group"), needs_owner(w))) {
        Some(("question", true)) => return "asks you".into(),
        Some(("ready", true)) => return "waits for your merge".into(),
        _ => {}
    }
    let waits = waits_for(row, waiting);
    if !waits.is_empty() {
        return waits;
    }
    let step = match step(row).as_str() {
        "claimed" => "planning".into(),
        step => String::from(step),
    };
    match works(row) || row["quiet_since"].is_string() {
        true => step,
        false => format!("idle, {step}"),
    }
}

/// How the queue, the accounts and the machines are: more words only for what is wrong.
/// Where the words do not fit in `most` lines, it first names all that is wrong.
fn foot(app: &App, width: usize, most: usize) -> (&'static str, Vec<String>) {
    let mut wrong: Vec<(String, String)> = Vec::new();
    for machine in app.all_machines() {
        let (symbol, says) = machine_says(app, machine);
        if symbol.content != " " {
            let name = app.machine_name(machine).to_string();
            wrong.push((name.clone(), format!("{name}: {says}")));
        }
    }
    for row in app.plans.iter().flatten() {
        let ((symbol, _), [name, says, resets, _]) = account(app, row);
        if symbol == WRONG || row["read_at"].is_null() {
            let says = format!("{name}: {says} {resets}");
            wrong.push((name.to_string(), says.trim_end().into()));
        }
    }
    if app.plans_error.is_some() {
        let says = "the accounts were not read, 4 says why";
        wrong.push(("accounts".into(), says.into()));
    }
    if let Some(bots) = &app.bots_line {
        let unread = bots["unread"].as_object().into_iter().flatten();
        // GitHub says what became of a run, not whether it failed.
        let unread = unread.map(|(name, _)| &**name).filter(|n| *n != "GitHub");
        let unread: Vec<&str> = unread.collect();
        if bots["failed"] != 0 {
            let says = format!("bots: {} failed, 6 shows them", bots["failed"]);
            wrong.push(("bots".into(), says));
        }
        if !unread.is_empty() {
            let says = format!("bots not read: {}", unread.join(", "));
            wrong.push(("bots not read".into(), says));
        }
    }
    let queued = app.count(Tab::Queue);
    if wrong.is_empty() {
        let fine = match app.plans.is_none() {
            true => "Machines are fine",
            false => "Accounts and machines are fine",
        };
        return (" ", lines(&format!("{queued} queued. {fine}"), width, most));
    }
    let (names, says): (Vec<_>, Vec<_>) = wrong.into_iter().unzip();
    let says = says.join(". ");
    let whole = format!("{queued} queued. {says}");
    if names.len() == 1 || lines(&whole, width, usize::MAX).len() <= most {
        return (WRONG, lines(&whole, width, most));
    }
    let (n, names) = (names.len(), names.join(", "));
    let named = format!("{queued} queued. {n} wrong: {names}. {says}");
    (WRONG, lines(&named, width, most))
}
