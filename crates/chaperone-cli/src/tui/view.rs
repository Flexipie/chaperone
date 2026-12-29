use chaperone_core::queue::Level;
use chaperone_core::usage::new_cached_total;
use chaperone_core::work::{self, GITHUB, LaneStory, Mark, MergePage, Point};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Position, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use serde_json::Value;

use super::app::{
    Act, App, Dialog, Issue, KEYS, Key, New, PANES, Pane, Step, TABS, Tab, lane_id, needs_owner,
    repo_name,
};
use super::data::{
    REPOS, age, checks_itself, count, lasted, local, now, short, str, until, with_key, works,
};
use super::theme::{ACCENT, BAD, BOLD, DIM, GOOD, NEEDS, Theme, spinner};
use crate::inbox::{decide, span};
use crate::lane::{COUNTED, spent, started, symbol};
use crate::lanes::MERGING;
use crate::orchestrate::ago;
use crate::suites;

const WIDE: u16 = 120;
/// A `lanes` row's new tokens, those read from cache and the total.
const TOKENS: [&str; 3] = ["tokens", "cache_read_tokens", "total_tokens"];
/// Home's panels go in two columns from this width.
const PANELS: u16 = 140;
/// The room of `? all` in the footer, which is never left out.
const HELP: u16 = 7;

struct Ui<'a> {
    buf: &'a mut Buffer,
    theme: &'a Theme,
    mouse: Position,
    hits: Vec<(Rect, Act)>,
    dialog_top: usize,
    height: usize,
    scrolled: [bool; TABS.len()],
    row_keys: Vec<&'static Key>,
}

const REPLACED: &str = "A newer chaperone is installed: q quits, then run chaperone again";

struct Panel<'a> {
    pane: Pane,
    name: &'static str,
    /// The page with the panel's full list.
    opens: &'static str,
    none: String,
    all: Vec<&'a Value>,
    rows: Vec<PanelRow>,
    first: usize,
    on: Option<(usize, bool)>,
}

type PanelRow = (Span<'static>, [String; 4]);

enum Entry {
    Head(String, usize),
    Gap,
    Row(usize, usize),
    Keys,
}

const NEWS_LINES: usize = 4;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let replaced = app.replaced.then(|| Err(REPLACED.into()));
    let news = app.news().cloned().or(replaced);
    let mut ui = Ui {
        buf: frame.buffer_mut(),
        theme: &app.theme,
        mouse: app.mouse,
        hits: Vec::new(),
        dialog_top: app.dialog_top,
        height: 0,
        scrolled: app.scrolled,
        row_keys: offered(app, true).collect(),
    };
    let row = |y: u16| {
        Rect {
            y: area.y + y,
            height: 1,
            ..area
        }
        .intersection(area)
    };
    ui.head(app, row(0), row(1));
    let mut body = Rect {
        y: area.y + 2,
        height: area.height.saturating_sub(4),
        ..area
    };
    let mut cursor = None;
    let filters = !matches!(app.tab, Tab::Usage | Tab::Bots);
    if app.filtered() && app.page.is_none() && filters {
        cursor = ui.filter(app, row(2));
        body.y += 1;
        body.height = body.height.saturating_sub(1);
    }
    let body = body.intersection(area);
    ui.height = body.height.into();
    let last = area.height.saturating_sub(1);
    let (mut top, mut page_top) = (app.top, app.page_top);
    if app.data.is_none() {
        let text = match &app.stale {
            Some((why, _)) => format!("The ledger cannot be read: {why}"),
            None => format!("{} Reading the ledger", spinner(app.frame)),
        };
        ui.middle(body, &text);
    } else if app.page.is_some() {
        page_top = ui.page(app, body);
    } else if app.bot.is_some() {
        page_top = ui.bot(app, body);
    } else {
        let at = app.tab as usize;
        top[at] = match app.tab {
            Tab::Home => ui.home(app, body),
            Tab::Inbox => ui.inbox(app, body),
            Tab::Lanes => ui.lanes(app, body),
            Tab::Queue => ui.queue(app, body),
            Tab::Usage => ui.usage(app, body),
            Tab::Merges => ui.merges(app, body),
            Tab::Bots => ui.bots(app, body),
        };
    }
    ui.rule(row(last.saturating_sub(1)));
    if let Some(news) = news {
        let (symbol, color, text) = match &news {
            Ok(text) => ("✓", GOOD, text),
            Err(text) => ("!", BAD, text),
        };
        let lines = lines(text, area.width.saturating_sub(6).into(), NEWS_LINES);
        let first = last.saturating_sub(lines.len() as u16);
        for (n, text) in (0..).zip(lines) {
            let symbol = if n == 0 { symbol } else { " " };
            let spans = vec![format!(" {symbol} ").fg(color), Span::raw(text), " ".into()];
            let place = row(first + n);
            if first + n + 1 < last {
                Clear.render(place, ui.buf);
            }
            ui.line(place, spans);
        }
    }
    if app.dialog.is_none() {
        ui.keys(app, row(last), false);
    }
    if let Some(dialog) = &app.dialog {
        ui.hits.clear();
        ui.buf.set_style(area, DIM);
        cursor = ui.dialog(app, dialog, area);
    }
    let (height, scrolled) = (ui.height, ui.scrolled);
    (app.dialog_top, app.hits) = (ui.dialog_top, ui.hits);
    (app.top, app.page_top) = (top, page_top);
    (app.scrolled, app.height) = (scrolled, height);
    if let Some(at) = cursor {
        frame.set_cursor_position(at);
    }
}

impl Ui<'_> {
    fn line(&mut self, area: Rect, spans: Vec<Span>) -> u16 {
        let line = Line::from(spans);
        let width = (line.width() as u16).min(area.width);
        if area.height > 0 {
            self.buf.set_line(area.x, area.y, &line, area.width);
        }
        width
    }

    fn text(&mut self, area: Rect, lines: &[Line], top: usize) {
        for (line, row) in lines.iter().skip(top).zip(area.rows()) {
            self.buf.set_line(row.x, row.y, line, row.width);
        }
    }

    fn middle(&mut self, area: Rect, text: &str) {
        let rows = area.rows().skip(usize::from(area.height) / 3);
        for (line, row) in wrap(&clean(text), area.width.into()).into_iter().zip(rows) {
            let line = Line::from(line).alignment(Alignment::Center);
            line.render(row, self.buf);
        }
    }

    fn rule(&mut self, area: Rect) {
        let rule = "─".repeat(area.width.into());
        self.line(area, vec![Span::styled(rule, self.theme.border())]);
    }

    fn hit(&mut self, area: Rect, act: Act) {
        if area.contains(self.mouse) {
            self.buf.set_style(area, self.theme.hover());
        }
        self.hits.push((area, act));
    }

    fn head(&mut self, app: &App, area: Rect, rule: Rect) {
        self.rule(rule);
        let mut x = area.x + self.line(area, vec![Span::styled(" chaperone", BOLD)]) + 2;
        let tabs = [
            (Tab::Home, "Home"),
            (Tab::Inbox, "Inbox"),
            (Tab::Lanes, "Lanes"),
            (Tab::Queue, "Queue"),
            (Tab::Usage, "Usage"),
            (Tab::Merges, "Merges"),
            (Tab::Bots, "Bots"),
        ];
        for (tab, name) in tabs {
            let on = app.tab == tab;
            if tab == Tab::Merges && !on && !app.has_merge_queue() {
                continue;
            }
            if !on && !app.knows(Act::Show(tab)) {
                continue;
            }
            let n = app.count(tab);
            let waits = tab == Tab::Inbox && n > 0;
            let label = if on { BOLD } else { Style::new() };
            let number = if waits { BOLD } else { Style::new() };
            let place = Rect {
                x,
                width: area.right().saturating_sub(x),
                ..area
            };
            let mut spans = vec![Span::styled(format!(" {name} "), label)];
            if !matches!(tab, Tab::Home | Tab::Usage | Tab::Merges) {
                spans.push(Span::styled(format!("{n} "), number));
            }
            let width = self.line(place, spans);
            let place = Rect { width, ..place };
            if on {
                let under = "━".repeat(width.into()).fg(ACCENT);
                self.line(
                    Rect {
                        y: rule.y,
                        height: rule.height,
                        ..place
                    },
                    vec![under],
                );
            }
            self.hit(place, Act::Show(tab));
            x += width + 1;
        }
        let state = match &app.stale {
            Some((why, since)) => {
                let text = format!("! rows are {}s old: {why} ", since.elapsed().as_secs());
                Span::raw(cut(&clean(&text), area.right().saturating_sub(x).into()))
            }
            None => {
                let mut text = String::from("live");
                for (name, read) in app.read() {
                    text += &format!(", {name} {}", read_at(read));
                }
                if app.read().values().any(|r| r["error"].is_string()) {
                    text.insert_str(0, "! ");
                }
                let room = area.right().saturating_sub(x + 1);
                Span::raw(cut(&clean(&text), room.into()) + " ")
            }
        };
        let left = area.right().saturating_sub(state.width() as u16).max(x);
        self.line(
            Rect {
                x: left,
                width: area.right().saturating_sub(left),
                ..area
            },
            vec![state],
        );
    }

    fn filter(&mut self, app: &App, area: Rect) -> Option<Position> {
        let (shown, all) = (app.rows(app.tab).len(), app.count(app.tab));
        let mut spans = vec![" / ".fg(ACCENT), Span::raw(app.filter.clone())];
        let end = Line::from(spans.clone()).width() as u16;
        if app.typing {
            spans.push("  type to filter, then ↵".into());
        }
        if let Some(repo) = &app.repo {
            spans.push(Span::raw("   repo "));
            spans.push(Span::raw(repo.clone()));
        }
        if app.tab != Tab::Home {
            spans.push(Span::raw(format!("   {shown} of {}", all.max(shown))));
        }
        self.line(area, spans);
        app.typing
            .then(|| Position::new((area.x + end).min(area.right().saturating_sub(1)), area.y))
    }

    fn keys(&mut self, app: &App, area: Rect, of_row: bool) {
        let mut x = area.x + 1;
        let rest = offered(app, false).filter(|_| !of_row);
        for key in self.row_keys.clone().into_iter().chain(rest) {
            let short = match key.act {
                Act::Back if app.page.is_none() && app.bot.is_none() => "clear",
                Act::Open => match app.opens() {
                    Some(Tab::Inbox) => "open the inbox",
                    Some(Tab::Lanes) => "open the lanes",
                    Some(Tab::Queue) => "open the queue",
                    Some(Tab::Usage) => "open usage",
                    Some(Tab::Bots) => "open the bots",
                    _ => key.short,
                },
                Act::Pause if app.tab == Tab::Bots => match app.bot_at() {
                    Some(bot) if bot["paused"] == true => "resume",
                    _ => key.short,
                },
                Act::Pause if app.is_paused(&app.paused_machine()) => "resume",
                Act::FullSend if app.sendable().is_some_and(sent) => "full send off",
                _ => key.short,
            };
            let spans = vec![
                Span::styled(key.shown, BOLD),
                Span::raw(format!(" {short}")),
            ];
            let width = Line::from(spans.clone()).width() as u16;
            let help = if of_row || key.act == Act::Help {
                0
            } else {
                HELP
            };
            if x + width + help > area.right() {
                continue;
            }
            let place = Rect { x, width, ..area };
            self.line(place, spans);
            if !of_row {
                self.hit(place, key.act);
            }
            x += width + 2;
        }
    }

    fn list(
        &mut self,
        app: &App,
        area: Rect,
        mut entries: Vec<Entry>,
        detail: &[Line],
        row: impl Fn(usize, usize) -> (Span<'static>, Vec<Vec<Span<'static>>>),
    ) -> usize {
        if !self.row_keys.is_empty() {
            add_keys(app, &mut entries);
        }
        let (height, need) = (usize::from(area.height), detail.len() + 1);
        let most = give_lines(&mut entries, height - need.min(height / 2), |i| {
            row(i, usize::MAX).1.len()
        });
        let left = height.saturating_sub(entries.len());
        let most_under = left.max(height / 2);
        let under = if most_under < 3 {
            0
        } else {
            need.min(most_under)
        };
        let list = entries.len().min(height - under);
        self.details(app, area, list, detail);
        let area = Rect {
            height: list as u16,
            ..area
        };
        self.height = list;
        let height = usize::from(area.height);
        let mut top = app.top[app.tab as usize].min(entries.len().saturating_sub(height));
        let at = entries
            .iter()
            .position(|e| matches!(e, Entry::Row(i, 0) if *i == app.selected()));
        if let Some(at) = at {
            let from = if at > 0 && matches!(entries[at - 1], Entry::Head(..)) {
                at - 1
            } else {
                at
            };
            let end = at + tall(&entries, at);
            let shown = top.min(from).max(end.saturating_sub(height)).min(at);
            let scrolled = &mut self.scrolled[app.tab as usize];
            if !*scrolled {
                top = shown;
            }
            *scrolled = shown != top;
        }
        let more = entries.len() > height;
        for ((n, entry), place) in entries.iter().enumerate().skip(top).zip(area.rows()) {
            let place = Rect {
                width: place.width.saturating_sub(more.into()),
                ..place
            };
            match entry {
                Entry::Gap => {}
                Entry::Keys => self.row_keys(app, place),
                Entry::Head(name, n) => {
                    let name = Span::styled(format!(" {}", clean(name)), BOLD);
                    self.line(place, vec![name, Span::raw(format!("  {n}"))]);
                }
                Entry::Row(i, line) => {
                    let on = *i == app.selected();
                    let (symbol, lines) = row(*i, most);
                    let mut spans = vec![if on { "▌".fg(ACCENT) } else { " ".into() }];
                    spans.push(if *line == 0 { symbol } else { " ".into() });
                    spans.push(" ".into());
                    spans.extend(lines.into_iter().nth(*line).unwrap_or_default());
                    self.line(place, spans);
                    if *line > 0 {
                        continue;
                    }
                    let both = Rect {
                        height: tall(&entries, n) as u16,
                        ..place
                    }
                    .intersection(area);
                    if on {
                        self.buf.set_style(both, self.theme.selected());
                    }
                    self.hit(both, Act::Row(*i));
                }
            }
        }
        if more && height > 0 {
            let size = (height * height / entries.len()).max(1);
            let from = top * (height - size) / (entries.len() - height);
            for y in from..from + size {
                let place = Rect::new(area.right() - 1, area.y + y as u16, 1, 1);
                self.line(place, vec![Span::styled("▐", self.theme.border())]);
            }
        }
        top
    }

    fn row_keys(&mut self, app: &App, place: Rect) {
        self.line(place, vec!["▌".fg(ACCENT)]);
        let keys = Rect {
            x: place.x + 2,
            width: place.width.saturating_sub(2),
            ..place
        };
        self.keys(app, keys.intersection(place), true);
    }

    fn details(&mut self, app: &App, area: Rect, from: usize, lines: &[Line]) {
        let mut rows = area.rows().skip(from);
        let Some(rule) = rows.next() else {
            return;
        };
        self.rule(rule);
        let room = usize::from(area.height) - from - 1;
        for (n, (line, row)) in lines.iter().zip(rows).enumerate() {
            let row = Rect {
                x: row.x + 1,
                width: row.width.saturating_sub(2),
                ..row
            };
            if n + 1 == room && lines.len() > room {
                let rest = match app.at().is_some() || app.tab == Tab::Bots {
                    true => "↵ shows the rest",
                    false => "…",
                };
                self.line(row, vec![rest.into()]);
            } else {
                self.buf.set_line(row.x, row.y, line, row.width);
            }
        }
    }

    fn home(&mut self, app: &App, area: Rect) -> usize {
        let mut first = 0;
        let mut panels = PANES.map(|pane| {
            let keys = !self.row_keys.is_empty();
            let panel = panel(app, pane, first, keys);
            first += panel.all.len().max(1);
            panel
        });
        if area.width < PANELS {
            return self.stack(app, area, &mut panels);
        }
        let (left, right) = panels.split_at_mut(2);
        let half = area.width / 2;
        let left_area = Rect {
            width: half - 1,
            ..area
        };
        let right_area = Rect {
            x: area.x + half + 1,
            width: area.width - half - 1,
            ..area
        };
        self.stack(app, left_area, left) + self.stack(app, right_area, right)
    }

    fn stack(&mut self, app: &App, area: Rect, panels: &mut [Panel]) -> usize {
        let heads = 2 * panels.len() - 1;
        let free = usize::from(area.height).saturating_sub(heads);
        let keys = |p: &Panel| usize::from(p.on.is_some_and(|(_, keys)| keys));
        let one = |p: &Panel| p.all.len().max(1) + keys(p);
        let spare = panels.iter().map(one).sum::<usize>() < free;
        if spare {
            panels.iter_mut().for_each(|p| p.show(app, 0, free));
        }
        let whole = |p: &Panel| {
            if spare {
                p.whole(area.width.into(), free) + keys(p)
            } else {
                one(p)
            }
        };
        let wants: Vec<_> = panels.iter().map(|p| [one(p), whole(p)]).collect();
        let given = by_turns(free, &wants);
        let (mut rows, mut top) = (area.rows(), 0);
        for (panel, given) in panels.iter_mut().zip(given) {
            let Some(head) = rows.next() else {
                break;
            };
            let keys = keys(panel).min(given.saturating_sub(1));
            let room = given - keys;
            let from = panel.on.map_or(0, |(on, _)| {
                let last = app.top[Tab::Home as usize].min(panel.all.len().saturating_sub(room));
                last.min(on).max((on + 1).saturating_sub(room))
            });
            top += from;
            if !spare {
                panel.show(app, from, room);
            }
            self.panel_head(panel, head, panel.all.len().saturating_sub(room));
            let lines = panel.lines(area.width.into(), room);
            for (at, lines) in (from..).zip(lines) {
                let on = panel.on.is_some_and(|(on, _)| on == at);
                let mut place = Rect { height: 0, ..area };
                for mut line in lines {
                    let Some(row) = rows.next() else {
                        break;
                    };
                    if on {
                        line[0] = "▌".fg(ACCENT);
                    }
                    self.line(row, line);
                    place.y = if place.height == 0 { row.y } else { place.y };
                    place.height += 1;
                }
                if on
                    && keys > 0
                    && let Some(row) = rows.next()
                {
                    self.row_keys(app, row);
                    place.height += 1;
                }
                if on {
                    self.buf.set_style(place, self.theme.selected());
                }
                self.hit(place, Act::Row(panel.first + at));
            }
            rows.next();
        }
        top
    }

    fn panel_head(&mut self, panel: &Panel, area: Rect, left_out: usize) {
        let says = match (left_out, panel.opens) {
            (0, opens) => opens.into(),
            (n, "") => format!("{n} more"),
            (n, opens) => format!("{n} more, {opens}"),
        };
        let name = Span::styled(format!(" {}", panel.name), BOLD);
        let count = match panel.all.len() {
            0 => " ".into(),
            n => format!("  {n} "),
        };
        let used = self.line(area, vec![name, Span::raw(count)]);
        let left = usize::from(area.width - used);
        let says = if says.is_empty() {
            says
        } else {
            format!(" {says}")
        };
        let rule = "─".repeat(left.saturating_sub(says.chars().count()));
        let rest = Rect {
            x: area.x + used,
            width: area.width - used,
            ..area
        };
        let rule = Span::styled(rule, self.theme.border());
        self.line(rest, vec![rule, Span::raw(says)]);
    }

    fn inbox(&mut self, app: &App, area: Rect) -> usize {
        let mut area = area;
        let rows = app.rows(Tab::Inbox);
        if !app.filtered() && app.count(Tab::Inbox) == 0 || rows.is_empty() {
            let none = if app.filtered() {
                "No match in the inbox"
            } else {
                &*none_of(app, "Nothing needs you", "")
            };
            if rows.is_empty() {
                self.middle(area, none);
                return 0;
            }
            self.line(area, vec![Span::styled(format!(" {none}"), BOLD)]);
            area.y += 2;
            area.height = area.height.saturating_sub(2);
        }
        let entries = grouped(&rows, |r| group(r).to_string());
        let width = usize::from(area.width);
        let keys = rows.iter().map(|r| key_at(app, r).chars().count());
        let key = keys.max().unwrap_or(0).min((width / 4).max(22)) + 2;
        let detail = self.item(app, rows[app.selected()], width.saturating_sub(2));
        self.list(app, area, entries, &detail, |i, most| {
            let row = rows[i];
            let (symbol, color) = state(Some(row), None, app.frame);
            let columns = [
                (&*key_at(app, row), key, 1),
                (
                    &*marked(app, row, asks(row)),
                    width.saturating_sub(key + 9),
                    most,
                ),
                (&*format!("{:>5}", since(app, row)), 7, 1),
            ];
            (Span::styled(symbol, color), grid(&columns, 2))
        })
    }

    fn item(&self, app: &App, row: &Value, width: usize) -> Vec<Line<'static>> {
        let lane = lane_id(row).and_then(|l| app.lane(l));
        let brief = lane.map_or(&Value::Null, |l| &l["handoff"]["handoff"]["brief"]);
        let decide = decide(row);
        let mut out = Prose::new(width);
        if row["group"] == "queue" || row["group"] == "repo" {
            out.field("Repo", str(row, "repo"));
            out.field("Task", str(row, "key"));
        } else if app.page.is_none() && row["decide"].is_null() {
            let title = lane.map_or(str(row, "title"), |l| str(l, "title"));
            out.field("Lane", &format!("{}  {title}", key(row)));
        }
        if let Some(secs) = row["age_secs"].as_u64() {
            let text = format!("{}, read {} ago", str(row, "machine"), span(secs));
            out.field("Machine", &text);
        }
        if let Some(d) = &decide {
            let label = if row["to"] == "orchestrator" {
                "Asks orch."
            } else {
                "Asks"
            };
            out.strong(label, &d.asks);
            for (label, text) in [
                ("Where", &d.place),
                ("Why", &d.why),
                ("Checked", &d.checked),
                ("A yes", &d.yes),
                ("Advice", &d.advice),
            ] {
                out.field(label, text);
            }
        }
        match str(row, "group") {
            "question" => {
                for (i, option) in row["options"].as_array().into_iter().flatten().enumerate() {
                    let label = if i == 0 { "Options" } else { "" };
                    out.field(label, &format!("- {}", option.as_str().unwrap_or_default()));
                }
                out.field("Answer", str(&row["answer"], "text"));
            }
            "ready" => {
                if decide.is_none() {
                    out.field("PR", str(row, "pr"));
                }
                if row["state"] == MERGING {
                    out.strong("Merges", str(row, "says"));
                }
                out.strong("Order", str(row, "order"));
                out.field("Why safe", str(brief, "merge_case"));
                out.list("By hand", &brief["check_by_hand"]);
            }
            "choice" => {
                out.strong("Chosen", str(row, "choice"));
                out.field("Why", str(row, "why"));
                out.field("You said", str(row, "instead"));
            }
            "queue" => out.strong(state_name(row), str(row, "says")),
            "repo" => {
                out.field("Now", str(row, "says"));
                if !row["level"].is_null() {
                    let (ran, failed) = (&row["timer_ran_at"], &row["timer_error"]);
                    let timer = match (failed.as_str(), ran.as_str()) {
                        (Some(why), _) => format!("failed: {why}"),
                        (None, Some(at)) => format!("ran {}", ago(at)),
                        (None, None) => "never ran".into(),
                    };
                    out.field("Timer", &timer);
                }
            }
            _ => {
                out.strong(state_name(row), str(row, "says"));
                let next = lane.map_or("", |l| str(l, "next_action"));
                out.field(
                    "Next",
                    if next.contains(str(row, "why")) {
                        ""
                    } else {
                        next
                    },
                );
                let terminal = lane_id(row).is_some_and(|l| app.has_terminal(l));
                let fix = match str(row, "state") {
                    "not cleaned up" => "clear what it names: the next clean-up tries again",
                    _ if terminal => "g opens its terminal, to go on there",
                    _ => "",
                };
                out.field("To fix", fix);
            }
        }
        out.0
    }

    fn lane_item(&self, app: &App, lane: &Value, width: usize) -> Vec<Line<'static>> {
        let mut out = Prose::new(width);
        let waiting = lane_id(lane).and_then(|l| app.waiting(l));
        match waiting {
            Some(row) => out.0 = self.item(app, row, width),
            None => {
                out.field("Lane", &format!("{}  {}", key(lane), str(lane, "title")));
                out.field("Waits for", &waits_for(lane, None));
            }
        }
        full_send(&mut out, lane);
        let last = age(str(lane, "last_activity_at"));
        out.field("Step", &format!("{}, last active {last}", step(lane)));
        if waiting.is_none_or(|w| w["group"] != "ready") {
            out.field("PR", str(lane, "pr"));
        }
        let runs = [
            &*model(lane),
            str(lane, "account"),
            app.machine_of(lane),
            str(lane, "branch"),
        ];
        let runs: Vec<&str> = runs.into_iter().filter(|r| !r.is_empty()).collect();
        out.field("Runs on", &runs.join(", "));
        if let Some(at) = lane["started_at"].as_str() {
            out.field(
                "Started",
                &format!("{}, running {}", local(at), lasted(at, None)),
            );
        }
        let tokens = TOKENS.map(|k| lane[k].as_i64());
        if tokens[0].is_some() {
            out.field("Tokens", &spent(tokens, count));
        }
        let handoff = &lane["handoff"]["handoff"];
        out.field("Goal", str(&handoff["brief"], "goal"));
        out.field("Handed off", &handed_off(lane));
        out.list("Decisions", &handoff["brief"]["decisions"]);
        out.0
    }

    fn lanes(&mut self, app: &App, area: Rect) -> usize {
        let rows = app.rows(Tab::Lanes);
        if rows.is_empty() {
            let none = if app.filtered() {
                "No lane matches"
            } else {
                "No lane is running. Press n to send work to the queue"
            };
            self.middle(area, none);
            return 0;
        }
        let gap = if area.width >= WIDE { 2 } else { 1 };
        let widest = |min: usize, max: usize, text: &dyn Fn(&Value) -> String| {
            let widths = rows.iter().map(|r| Span::raw(text(r)).width());
            widths.max().unwrap_or(0).clamp(min, max) + gap
        };
        let key = widest(4, 12, &|r| lane_key(r).to_string());
        let name_w = match area.width {
            160.. => 24,
            WIDE.. => 14,
            _ => 7,
        };
        let (model_w, account_w) = (
            widest(5, name_w.max(10), &model),
            widest(8, name_w.max(8), &|r| str(r, "account").into()),
        );
        let machine = widest(7, name_w, &|r| app.machine_of(r).to_string());
        let (step_w, age_w, run_w, new_w) = (8 + gap, 4 + gap, 5 + gap, 7 + gap);
        let started = |r: &Value| r["started_at"].as_str().map_or("-".into(), local);
        let fixed = 3 + key + step_w + age_w + run_w + model_w + machine + new_w;
        let mut free = usize::from(area.width).saturating_sub(fixed);
        // What a title had at 80 columns before RUN, TOTAL and STARTED came (#800).
        let least = (36 + 2 * gap).saturating_sub(key + model_w.min(10 + gap));
        let wide = area.width >= WIDE;
        let mut room = true;
        let mut extra = |width: usize, always: bool| {
            room = always || (room && free >= least + width);
            let width = if room { width } else { 0 };
            free = free.saturating_sub(width);
            width
        };
        let total_w = extra(7 + gap, wide);
        let started_w = extra(widest(7, 12, &started), wide);
        let account_w = extra(account_w, false);
        let free = free.max(4);
        let waiting = |r: &Value| app.waiting(lane_id(r)?);
        let any_waits = rows.iter().any(|r| !waits_for(r, waiting(r)).is_empty());
        let title = if free > 40 && any_waits {
            let titles = widest(5, free, &|r| marked(app, r, str(r, "title")));
            let waits = widest(9, free, &|r| waits_for(r, waiting(r)));
            share(free, titles, waits)
        } else {
            free
        };
        let columns = |lane: [&str; 12], most: usize| {
            let widths = [
                (key, 1),
                (title, most),
                (free - title, most),
                (step_w, 1),
                (age_w, 1),
                (started_w, 1),
                (run_w, 1),
                (model_w, 1),
                (account_w, 1),
                (machine, 1),
                (new_w, 1),
                (total_w, 1),
            ];
            let cells: Vec<_> = (lane.iter().zip(widths))
                .map(|(text, (width, most))| (*text, width, most))
                .collect();
            grid(&cells, gap)
        };
        let names = [
            "LANE",
            "TITLE",
            "WAITS FOR",
            "STEP",
            "LAST",
            "STARTED",
            "RUN",
            "MODEL",
            "ACCOUNT",
            "MACHINE",
            "NEW TOK",
            "  TOTAL",
        ];
        let mut head = vec![Span::raw("   ")];
        let named = columns(names, 1).into_iter().flatten();
        head.extend(named.map(Stylize::bold));
        self.line(area.rows().next().unwrap_or(area), head);
        let list = Rect {
            y: area.y + 1,
            height: area.height.saturating_sub(1),
            ..area
        };
        let entries = grouped(&rows, |r| repo_name(r).to_string());
        let detail = self.lane_item(
            app,
            rows[app.selected()],
            usize::from(area.width).saturating_sub(2),
        );
        self.list(app, list, entries, &detail, |i, most| {
            let row = rows[i];
            let waiting = waiting(row);
            let (symbol, color) = state(waiting, Some(row), app.frame);
            let or = |s: &str| {
                if s.is_empty() {
                    "-".to_string()
                } else {
                    s.to_string()
                }
            };
            let waits = if title < free {
                waits_for(row, waiting)
            } else {
                String::new()
            };
            // An older chaperone on another machine sends `tokens` alone.
            let tokens = |k: &str| row[k].as_i64().map_or("-".into(), count);
            let columns = columns(
                [
                    lane_key(row),
                    &marked(app, row, str(row, "title")),
                    &waits,
                    &step(row),
                    &age(str(row, "last_activity_at")),
                    &started(row),
                    &lasted(str(row, "started_at"), None),
                    &or(&model(row)),
                    &or(str(row, "account")),
                    app.machine_of(row),
                    &format!("{:>7}", tokens("tokens")),
                    &format!("{:>7}", tokens("total_tokens")),
                ],
                most,
            );
            (Span::styled(symbol, color), columns)
        })
    }

    fn queue_state(
        &mut self,
        app: &App,
        machine: &str,
        name: usize,
        area: Rect,
        most: usize,
    ) -> u16 {
        let queue = app.state(machine);
        let lanes = queue["running"].as_array().map_or(&[][..], Vec::as_slice);
        let (working, waiting) = running(queue);
        let (mut symbol, mut text) = match (
            app.is_paused(machine),
            queue["limits"]["machine"].as_u64(),
            queue["stopped"].as_str(),
        ) {
            (true, ..) => {
                let press = match app.paused_machine() == machine {
                    true => "p resumes",
                    false => "p on its line under l resumes",
                };
                let text = format!("Paused, {press}: no lane starts. {working} working{waiting}");
                ("‖".fg(NEEDS), text)
            }
            _ if queue["limits"].is_null() => (" ".into(), "not read yet".into()),
            (_, None, _) => (
                "!".fg(BAD),
                format!(
                    "No limit is set, so no lane starts: l sets one. {working} working{waiting}"
                ),
            ),
            (_, Some(n), Some(why)) => (
                "!".fg(BAD),
                format!("{working} of {n} lanes working{waiting}. The last start failed: {why}"),
            ),
            (_, Some(n), None) => (
                " ".into(),
                format!("{working} of {n} lanes working{waiting}"),
            ),
        };
        if let Some(why) = queue["error"].as_str() {
            (symbol, text) = ("!".fg(BAD), format!("{text}. Not read again: {why}"));
        }
        let mut limits = String::new();
        for (repo, n) in queue["limits"]["repos"].as_object().into_iter().flatten() {
            let of = |r: &&Value| str(r, "repo").eq_ignore_ascii_case(repo);
            let here = lanes.iter().filter(at_work).filter(of);
            let name = repo.rsplit('/').next().unwrap_or_default();
            limits += &format!("   {name} {} of {n}", here.count());
        }
        let width = usize::from(area.width).saturating_sub(4 + name);
        let lines = lines(&(text + &limits), width, most);
        for (n, (line, row)) in lines.iter().zip(area.rows()).enumerate() {
            let (machine, symbol) = match n {
                0 => (app.machine_name(machine), symbol.clone()),
                _ => ("", " ".into()),
            };
            let machine = cell(machine, name, BOLD);
            let line = Span::raw(line.clone());
            self.line(row, vec![" ".into(), machine, symbol, " ".into(), line]);
        }
        lines.len() as u16
    }

    fn queue(&mut self, app: &App, area: Rect) -> usize {
        let machines: Vec<&str> = app.all_machines().collect();
        let widths = machines.iter().map(|m| app.machine_name(m).chars().count());
        let name = match machines.len() {
            1 => 0,
            _ => widths.max().unwrap_or(0) + 2,
        };
        let most = (usize::from(area.height) / 4 / machines.len()).max(1);
        let mut above = 0;
        for machine in &machines {
            let below = Rect {
                y: area.y + above,
                height: area.height.saturating_sub(above),
                ..area
            };
            above += self.queue_state(app, machine, name, below.intersection(area), most);
        }
        above += 1;

        let rows = app.rows(Tab::Queue);
        let mut list = Rect {
            y: area.y + above,
            height: area.height.saturating_sub(above),
            ..area
        }
        .intersection(area);
        if rows.is_empty() {
            let none = if app.filtered() {
                "No match in the queue"
            } else {
                "The queue is empty. Press n to send work to it"
            };
            self.middle(list, none);
            return 0;
        }
        let order = |row: &Value| {
            let items = app.data.iter().flat_map(|d| &d.queue);
            let same = items.filter(|i| i["machine"] == row["machine"]);
            1 + same.take_while(|i| i["key"] != row["key"]).count()
        };
        let item = rows[app.selected()];
        let mut out = Prose::new(usize::from(area.width).saturating_sub(2));
        out.strong(
            "Item",
            &format!("{}  {}", str(item, "key"), app.title(str(item, "key"))),
        );
        out.field("Waits for", waits_in_queue(item));
        full_send(&mut out, item);
        let level = app.level(str(item, "repo"), str(item, "machine"));
        let level = level.map_or("its level was not read yet", Level::name);
        out.field("Repo", &format!("{}, {level}", str(item, "repo")));
        if let Some(secs) = item["age_secs"].as_u64() {
            let text = format!("{}, read {} ago", str(item, "machine"), span(secs));
            out.field("Machine", &text);
        }
        out.field("Label", str(item, "label"));
        out.list("After", &item["after"]);
        out.field("Spec", str(item, "spec"));
        out.field("Agent", str(item, "agent"));

        let gap = if area.width >= WIDE { 2 } else { 1 };
        let widest = |max: usize, name: &str, text: &dyn Fn(&Value) -> String| {
            let widths = rows.iter().map(|r| Span::raw(text(r)).width());
            match widths.max().unwrap_or(0) {
                0 => 0,
                n => n.clamp(name.len().min(max), max) + gap,
            }
        };
        let wide = usize::from(area.width) / 5;
        let key = widest(wide.max(18), "ISSUE", &key_of);
        let label = widest(if gap == 2 { 20 } else { 10 }, "LABEL", &|r| {
            str(r, "label").into()
        });
        let place = 2 + gap;
        let free = usize::from(area.width).saturating_sub(place + key + label + 5 + 5);
        let titles = widest(free, "TITLE", &|r| marked(app, r, app.title(str(r, "key"))));
        let titles = share(
            free,
            titles,
            widest(free, "WAITS FOR", &|r| waits_short(r).into()),
        );
        let why = free.saturating_sub(titles);
        let columns = |c: [&str; 6], most: usize| {
            let (number, added) = (format!("{:>2}", c[0]), format!("{:>5}", c[5]));
            let cells = [
                (&*number, place, 1),
                (c[1], key, 1),
                (c[2], titles, most),
                (c[3], label, most),
                (c[4], why, most),
                (&*added, 5 + gap, 1),
            ];
            grid(&cells, gap)
        };
        let mut head = vec![Span::raw("   ")];
        let names = ["#", "ISSUE", "TITLE", "LABEL", "WAITS FOR", "ADDED"];
        let named = columns(names, 1).into_iter().flatten();
        head.extend(named.map(Stylize::bold));
        self.line(list.rows().next().unwrap_or(list), head);
        list.y += 1;
        list.height = list.height.saturating_sub(1);
        let one = machines.len() == 1 && rows.iter().all(|r| str(r, "machine") == app.machine);
        let entries = match one {
            true => (0..rows.len()).map(|i| Entry::Row(i, 0)).collect(),
            false => grouped(&rows, |r| match r["age_secs"].as_u64() {
                Some(secs) => format!("{}, read {} ago", str(r, "machine"), span(secs)),
                None => app.machine_of(r).to_string(),
            }),
        };
        self.list(app, list, entries, &out.0, |i, most| {
            let row = rows[i];
            let (symbol, color) = queue_state(row);
            let columns = columns(
                [
                    &order(row).to_string(),
                    &key_of(row),
                    &marked(app, row, app.title(str(row, "key"))),
                    str(row, "label"),
                    waits_short(row),
                    &age(str(row, "added_at")),
                ],
                most,
            );
            (Span::styled(symbol, color), columns)
        })
    }

    fn usage(&mut self, app: &App, area: Rect) -> usize {
        let reading = app.reading_plans();
        let (mark, said) = match (&app.plans_error, reading) {
            (Some(why), _) => ("!".fg(BAD), why.as_str()),
            (None, true) => (
                spinner(app.frame).fg(ACCENT),
                "Asking every account what is left",
            ),
            (None, false) => (" ".into(), "What is left on each account"),
        };
        let width = usize::from(area.width);
        let mut out = Vec::new();
        let mut machine = "";
        let accounts = app.plans.as_deref().unwrap_or_default();
        let widest = |min: usize, max: usize, widths: &mut dyn Iterator<Item = usize>| {
            widths.max().unwrap_or(0).clamp(min, max)
        };
        let names = widest(
            8,
            24.max(width / 5),
            &mut accounts.iter().map(|r| account_name(r).chars().count()),
        );
        let windows = |r: &Value| r["windows"].as_array().cloned().unwrap_or_default();
        let all = accounts.iter().flat_map(windows);
        let window_w = widest(
            4,
            16.max(width / 8),
            &mut all.map(|w| str(&w, "name").chars().count()),
        );
        // A symbol, the percentage, the reset and the gaps between them.
        let bar_w = width.saturating_sub(names + window_w + 33).max(4);
        for row in accounts {
            if !out.is_empty() {
                out.push(Line::default());
            }
            if str(row, "machine") != machine {
                machine = str(row, "machine");
                out.push(Line::from(Span::styled(
                    format!(" {}", clean(machine)),
                    BOLD,
                )));
            }
            let mut notes = Vec::new();
            if row["shared"] == true {
                notes.push("shared".to_string());
            }
            if let Some(at) = row["read_at"].as_str() {
                notes.push(match age(at) {
                    now if now == "now" => "read just now".into(),
                    age => format!("read {age} ago"),
                });
            }
            let used = &row["lane_tokens"];
            if used.is_object() {
                let fresh = ["uncached_input", "cache_write", "output"];
                let sum = fresh.iter().filter_map(|k| used[k].as_i64()).sum();
                notes.push(format!(
                    "lanes used {} in {} days",
                    count(sum),
                    used["days"]
                ));
            }
            let mut first = cell(&account_name(row), names, Style::new());
            let failed = row["error"].as_str();
            for w in windows(row) {
                let left = w["left_percent"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0);
                let resets = w["resets_at"].as_str();
                let past = resets.is_some_and(|at| until(at).is_none());
                let resets = match resets.and_then(until) {
                    Some(when) => format!("resets in {when}"),
                    None if past => "has reset since".into(),
                    None => "no reset named".into(),
                };
                let (symbol, color) = match left {
                    _ if past || failed.is_some() => ("○", Style::new()),
                    left => left_mark(left),
                };
                let full = (left / 100.0 * bar_w as f64).round() as usize;
                out.push(Line::from(vec![
                    Span::raw("   "),
                    std::mem::replace(&mut first, Span::raw(" ".repeat(names))),
                    Span::raw("  "),
                    cell(str(&w, "name"), window_w + 1, Style::new()),
                    Span::styled(format!("{symbol} "), color),
                    Span::styled("━".repeat(full), color),
                    Span::styled("─".repeat(bar_w - full), self.theme.border()),
                    Span::raw(format!(" {left:>3.0}%  ")),
                    Span::raw(cut(&resets, 18)),
                ]));
            }
            let room = width.saturating_sub(names + 7).max(8);
            if let Some(why) = failed {
                for (i, line) in wrap(&clean(why), room).into_iter().enumerate() {
                    let mark = if i == 0 { "! " } else { "  " };
                    let first = std::mem::replace(&mut first, Span::raw(" ".repeat(names)));
                    out.push(Line::from(vec![
                        "   ".into(),
                        first,
                        "  ".into(),
                        mark.fg(BAD),
                        line.into(),
                    ]));
                }
            }
            for line in wrap(&notes.join(", "), room) {
                let first = std::mem::replace(&mut first, Span::raw(" ".repeat(names)));
                out.push(Line::from(vec![
                    "   ".into(),
                    first,
                    "  ".into(),
                    line.into(),
                ]));
            }
        }
        let mut head = Prose::new(width.saturating_sub(2));
        head.point(mark, said, Style::new());
        let above = head.0.len() as u16 + 1;
        for (line, row) in head.0.into_iter().zip(area.rows()) {
            self.line(row, [vec![" ".into()], line.spans].concat());
        }
        let body = Rect {
            y: area.y + above,
            height: area.height.saturating_sub(above),
            ..area
        }
        .intersection(area);
        self.height = body.height.into();
        if app.plans.as_ref().is_some_and(Vec::is_empty) {
            self.middle(body, "plans.toml lists no account");
        }
        let top = app.top[Tab::Usage as usize].min(out.len().saturating_sub(body.height.into()));
        self.text(body, &out, top);
        if out.len() > top + usize::from(body.height) && body.height > 0 {
            let more = Rect::new(body.right() - 1, body.bottom() - 1, 1, 1);
            self.line(more, vec![Span::raw("↓")]);
        }
        top
    }

    fn merges(&mut self, app: &App, area: Rect) -> usize {
        let width = usize::from(area.width);
        let mut above = Prose::new(width.saturating_sub(2));
        if let Some(why) = &app.merge_queues_error {
            above.point("!".fg(BAD), why, Style::new());
        } else if app.merge_queues.is_null() {
            let mark = spinner(app.frame).fg(ACCENT);
            above.point(mark, "Asking GitHub for the merge queues", Style::new());
        }
        let queues = app.merge_queues.as_object();
        for (repo, read) in queues.into_iter().flatten() {
            if app.merges.iter().any(|r| r["repo"] == **repo) {
                continue;
            }
            let (mark, none) = match read["error"].is_string() {
                true => ("!".fg(BAD), ""),
                false => (" ".into(), "no PR in the merge queue, "),
            };
            let text = format!("{repo}: {none}{}", merge_queue_read(read));
            above.point(mark, &text, Style::new());
        }
        let mut list = self.above(area, above);
        let rows = app.rows(Tab::Merges);
        if rows.is_empty() {
            let none = "No merge queue in the repos of these lanes";
            if app.filtered() || queues.is_some_and(|q| q.is_empty()) {
                self.middle(list, &none_of(app, none, ""));
            }
            return 0;
        }

        let row = rows[app.selected()];
        let mut out = Prose::new(width.saturating_sub(2));
        let title = format!("{}  {}", str(row, "pr"), str(row, "title"));
        out.strong("PR", &title);
        out.field("Author", str(row, "author"));
        let waits = age(str(row, "enqueued_at"));
        let state = format!(
            "position {}, {}, for {waits}",
            row["position"],
            str(row, "state")
        );
        out.field("In queue", &state);
        out.field("Lane", str(row, "key"));
        if row["own"] == true {
            out.field("*", "yours, or a lane's");
        }

        let gap = if area.width >= WIDE { 2 } else { 1 };
        let widest = |min: usize, max: usize, text: &dyn Fn(&Value) -> String| {
            let widths = rows.iter().map(|r| Span::raw(text(r)).width());
            widths.max().unwrap_or(0).clamp(min, max) + gap
        };
        let place = widest(1, 4, &|r| r["position"].to_string());
        let number = widest(2, 8, &|r| format!("#{}", r["number"]));
        let state = widest(5, 14, &|r| str(r, "state").into());
        let (author, added) = match width {
            80.. => (widest(6, 16, &|r| str(r, "author").into()), 5 + gap),
            _ => (0, 0),
        };
        let lane = match area.width {
            WIDE.. => widest(4, 24, &key_of_lane),
            _ => 0,
        };
        let fixed = place + number + state + author + added + lane + 4;
        let title = width.saturating_sub(fixed).max(4);
        let columns = |c: [&str; 7], most: usize| {
            let cells = [
                (c[0], place, 1),
                (c[1], number, 1),
                (c[2], state, 1),
                (c[3], title, most),
                (c[4], author, 1),
                (c[5], lane, 1),
                (c[6], added, 1),
            ];
            grid(&cells, gap)
        };
        let mut head = vec![Span::raw("   ")];
        let names = ["#", "PR", "STATE", "TITLE", "AUTHOR", "LANE", "ADDED"];
        head.extend(columns(names, 1).into_iter().flatten().map(Stylize::bold));
        self.line(list.rows().next().unwrap_or(list), head);
        list.y += 1;
        list.height = list.height.saturating_sub(1);
        let entries = grouped(&rows, |r| {
            let repo = str(r, "repo");
            format!("{repo}, {}", merge_queue_read(&app.merge_queues[repo]))
        });
        self.list(app, list, entries, &out.0, |i, most| {
            let row = rows[i];
            let columns = columns(
                [
                    &row["position"].to_string(),
                    &format!("#{}", row["number"]),
                    str(row, "state"),
                    str(row, "title"),
                    str(row, "author"),
                    &key_of_lane(row),
                    &age(str(row, "enqueued_at")),
                ],
                most,
            );
            if row["own"] != true {
                return (" ".into(), columns);
            }
            let bold = |line: Vec<Span<'static>>| line.into_iter().map(Stylize::bold).collect();
            let columns = columns.into_iter().map(bold).collect();
            (Span::styled("*", BOLD.fg(ACCENT)), columns)
        })
    }

    /// Shows `lines` over a list, and returns the room left for it.
    fn above(&mut self, area: Rect, Prose(mut lines, _): Prose) -> Rect {
        let most = usize::from(area.height) / 2;
        if lines.len() > most {
            lines.truncate(most.saturating_sub(1));
            lines.push(Line::from("  …"));
        }
        for (line, row) in lines.iter().zip(area.rows()) {
            self.line(row, [vec![" ".into()], line.spans.clone()].concat());
        }
        let used = lines.len() as u16 + u16::from(!lines.is_empty());
        Rect {
            y: area.y + used,
            height: area.height.saturating_sub(used),
            ..area
        }
        .intersection(area)
    }

    fn bots(&mut self, app: &App, area: Rect) -> usize {
        let width = usize::from(area.width);
        let mut above = Prose::new(width.saturating_sub(2));
        let line = app.bots_line.as_ref().unwrap_or(&Value::Null);
        for (name, why) in line["unread"].as_object().into_iter().flatten() {
            let why = why.as_str().unwrap_or_default();
            let said = match why.starts_with(&**name) {
                true => why.into(),
                false => format!("{name}: {why}"),
            };
            above.point("!".fg(BAD), &said, Style::new());
        }
        let mut list = self.above(area, above);
        let rows = app.rows(Tab::Bots);
        let Some(bot) = app.bot_at() else {
            self.middle(list, "No bot is listed");
            return 0;
        };
        let detail = bot_item(app, bot, width.saturating_sub(2));

        let gap = if area.width >= WIDE { 2 } else { 1 };
        let widest = |min: usize, max: usize, text: &dyn Fn(&Value) -> String| {
            let widths = rows.iter().map(|r| Span::raw(text(r)).width());
            widths.max().unwrap_or(0).clamp(min, max) + gap
        };
        let name = widest(3, 24.max(width / 4), &|b| bot_name(b).into());
        let now_w = widest(3, 20.max(width / 4), &bot_now);
        let (next, tokens) = match area.width {
            100.. => (widest(4, 10, &bot_next), widest(5, 13, &bot_tokens)),
            _ => (0, 0),
        };
        let last = width
            .saturating_sub(name + now_w + next + tokens + 4)
            .max(4);
        let columns = |c: [&str; 5], most: usize| {
            let cells = [
                (c[0], name, 1),
                (c[1], now_w, 1),
                (c[2], last, most),
                (c[3], next, 1),
                (c[4], tokens, 1),
            ];
            grid(&cells, gap)
        };
        let mut head = vec![Span::raw("   ")];
        let names = ["BOT", "NOW", "LAST RUN", "NEXT", "TOKENS"];
        head.extend(columns(names, 1).into_iter().flatten().map(Stylize::bold));
        self.line(list.rows().next().unwrap_or(list), head);
        list.y += 1;
        list.height = list.height.saturating_sub(1);
        let now = now();
        let entries = grouped(&rows, |b| bot_read(app, b, now));
        self.list(app, list, entries, &detail, |i, most| {
            let bot = rows[i];
            let run = bot["runs"].get(0).map_or("never ran".into(), ran);
            let texts = [
                bot_name(bot),
                &bot_now(bot),
                &run,
                &bot_next(bot),
                &bot_tokens(bot),
            ];
            let (symbol, style) = match bot["runs"][0]["ok"].as_bool() {
                _ if bot["running"].is_object() => (spinner(app.frame), Style::new().fg(ACCENT)),
                Some(false) => ("!", BOLD.fg(BAD)),
                _ if bot["paused"] == true || bot["stopped"] == true => ("‖", BOLD.fg(NEEDS)),
                _ => ("○", Style::new()),
            };
            (Span::styled(symbol, style), columns(texts, most))
        })
    }

    fn bot(&mut self, app: &App, area: Rect) -> usize {
        let Some(bot) = app.bot_at() else {
            self.middle(area, "This bot is not listed any more");
            return 0;
        };
        let body = area.inner(ratatui::layout::Margin::new(1, 0));
        let height = usize::from(body.height);
        let lines = bot_item(app, bot, usize::from(body.width).saturating_sub(1));
        let top = app.page_top.min(lines.len().saturating_sub(height));
        self.text(body, &lines, top);
        if lines.len() > top + height && height > 0 {
            let more = Rect::new(body.right(), body.bottom() - 1, 1, 1);
            self.line(more, vec!["↓".into()]);
        }
        top
    }

    fn page(&mut self, app: &App, area: Rect) -> usize {
        let (Some(id), Some(story)) = (app.at(), app.story()) else {
            self.middle(area, &format!("{} Reading the lane", spinner(app.frame)));
            return 0;
        };
        let story = match story {
            Ok(story) => story,
            Err(why) => {
                self.middle(area, &format!("This lane cannot be read: {why}"));
                return 0;
            }
        };
        let (waiting, lane) = (app.waiting(id), app.lane(id));
        let read = page_read(app);
        let (symbol, color) = state(waiting, lane, app.frame);
        let w = &story.item;
        let key = w
            .source_id
            .clone()
            .unwrap_or_else(|| format!("work {}", id.1));
        let width = usize::from(area.width).saturating_sub(4);
        let title = format!("{key}{}  {}", on(app, id.0), w.title);
        let title = cut(&clean(&title), width);
        let head = Rect { height: 1, ..area }.intersection(area);
        self.line(
            head,
            vec![
                Span::styled(format!(" {symbol} "), color),
                Span::styled(title, BOLD),
            ],
        );
        let mut body = area.inner(ratatui::layout::Margin::new(1, 0));
        body.y += 2;
        body.height = body.height.saturating_sub(2);
        let mut side = None;
        if area.width >= WIDE {
            let width = area.width / 3;
            body.width -= width + 2;
            side = Some(Rect {
                x: body.right() + 2,
                width,
                ..body
            });
        }
        let width = usize::from(body.width).saturating_sub(1);
        let mut out = Prose::new(width);
        if side.is_none() {
            out.field("Read", &read);
            facts(&mut out, story, lane);
        }
        match waiting {
            Some(row) if row["state"] == MERGING => out.head(group(row)),
            Some(_) => out.head("Waits for you"),
            None => {}
        }
        for (i, row) in app.asks_of(id).enumerate() {
            if i > 0 {
                out.gap();
            }
            out.0.extend(self.item(app, row, width));
        }
        let said = lane.map_or(String::new(), handed_off);
        if !said.is_empty() {
            out.head("Handed off");
            out.point(" ".into(), &said, Style::new());
        }
        prose(&mut out, story);
        if side.is_none() {
            checks(&mut out, story);
        }
        plan(&mut out, story);
        let lines = out.0;
        let top = app
            .page_top
            .min(lines.len().saturating_sub(body.height.into()));
        self.text(body, &lines, top);
        if lines.len() > top + usize::from(body.height) && body.height > 0 {
            let more = Span::raw("↓");
            self.line(Rect::new(body.right(), body.bottom() - 1, 1, 1), vec![more]);
        }
        if let Some(side) = side {
            for y in side.rows() {
                let bar = Span::styled("│", self.theme.border());
                self.line(
                    Rect {
                        x: side.x - 1,
                        width: 1,
                        ..y
                    },
                    vec![bar],
                );
            }
            let side = Rect {
                x: side.x + 1,
                width: side.width - 1,
                ..side
            };
            let mut out = Prose::new(side.width.into());
            out.field("Read", &read);
            facts(&mut out, story, lane);
            checks(&mut out, story);
            self.text(side, &out.0, 0);
        }
        top
    }

    fn dialog(&mut self, app: &App, dialog: &Dialog, area: Rect) -> Option<Position> {
        let widest = if matches!(dialog, Dialog::New(_) | Dialog::Merge { .. }) {
            110
        } else {
            78
        };
        let width = area.width.saturating_sub(4).min(widest);
        let inner = usize::from(width).saturating_sub(4);
        let mut out = Prose::new(inner);
        let mut field = None;
        let mut picks: Vec<(usize, usize)> = Vec::new();
        let (title, buttons): (String, &[(Act, &str, &str)]) = match dialog {
            Dialog::Help => {
                let keys = KEYS.iter().filter(|k| !k.long.is_empty());
                let keys: Vec<_> = keys.filter(|k| app.knows(k.act)).collect();
                let half = keys.len().div_ceil(2);
                let text = (inner / 2).saturating_sub(10);
                for (n, left) in keys[..half].iter().enumerate() {
                    let two = [Some(left), keys.get(half + n)];
                    let two = two.into_iter().flatten().flat_map(|k| {
                        let shown = Span::styled(format!("{:<9}", k.shown), BOLD);
                        [shown, cell(k.long, text, Style::new()), " ".into()]
                    });
                    out.0.push(Line::from_iter(two));
                }
                out.gap();
                let symbols = [
                    ("?", NEEDS, "asks you a question"),
                    ("✓", GOOD, "ready to merge"),
                    ("!", BAD, "blocked or nearly used up"),
                    (spinner(app.frame), ACCENT, "its agent or check is working"),
                    ("○", Color::Reset, "idle, or not known"),
                    ("▸", GOOD, "starts next"),
                    ("·", Color::Reset, "waits for something else"),
                    ("▾", NEEDS, "a quarter or less is left"),
                    (SENT, Color::Reset, "full send is on"),
                ];
                for two in symbols.chunks(2) {
                    let two = two.iter().flat_map(|(symbol, color, what)| {
                        let symbol = format!("{symbol:<9}").fg(*color);
                        [symbol, cell(what, text, Style::new()), " ".into()]
                    });
                    out.0.push(Line::from_iter(two));
                }
                ("Keys".into(), &[(Act::Cancel, "esc", "close")])
            }
            Dialog::Answer { row, text, at, .. } => {
                let lines = self.item(app, row, inner);
                out.0.extend(lines);
                out.gap();
                field = Some(out.input(text, *at));
                if row["group"] == "choice" {
                    let title = format!("What to do instead, on {}", key(row));
                    let buttons = &[
                        (Act::Confirm, "↵", "overrule"),
                        (Act::Cancel, "esc", "cancel"),
                    ];
                    (title, buttons)
                } else {
                    (
                        format!("Answer {}", key(row)),
                        &[
                            (Act::Confirm, "↵", "send"),
                            (Act::Suggest, "tab", "fill in a suggestion"),
                            (Act::Cancel, "esc", "cancel"),
                        ],
                    )
                }
            }
            Dialog::New(new) => {
                let room = usize::from(area.height).saturating_sub(12).max(1);
                match new.step {
                    Step::Repo => {
                        field = Some(out.input(&new.text, new.at));
                        out.0.push(Line::default());
                        let typed = new.typed();
                        let repos = app.repo_choices(&typed);
                        let from = window(new.selected, repos.len(), room);
                        let many = app.all_machines().count() > 1;
                        for (i, (repo, machine)) in repos.iter().enumerate().skip(from).take(room) {
                            picks.push((out.0.len(), i));
                            let (symbol, what) = match app.level(repo, machine) {
                                Some(Level::Auto) => {
                                    ("●".fg(GOOD), "auto: lanes start by themselves")
                                }
                                Some(Level::Watch) => ("○".fg(GOOD), "watch: its items wait"),
                                Some(Level::Off) => (Span::raw("○"), "off: its items wait"),
                                None => (Span::raw("○"), "its level was not read yet"),
                            };
                            let name = inner.saturating_sub(4 + what.len());
                            let on = if many { app.machine_name(machine) } else { "" };
                            let on_w = if many { (name / 3).min(12) } else { 0 };
                            out.0.push(Line::from(vec![
                                pointer(i == new.selected),
                                symbol,
                                " ".into(),
                                cell(repo, name - on_w, Style::new()),
                                cell(on, on_w, Style::new()),
                                Span::raw(what),
                            ]));
                        }
                        out.fill(app.repo_choices("").len().min(room), repos.len());
                        let github = app.repos.as_ref().map(|r| {
                            r.as_ref()
                                .map(|all| match all.len() {
                                    REPOS => "Not all your repos. Type the owner/name of another",
                                    _ => "",
                                })
                                .map_err(String::as_str)
                        });
                        out.note(app.frame, github, "your repos on GitHub", repos.is_empty());
                        (
                            "New work: which repo?".into(),
                            &[(Act::Confirm, "↵", "choose"), (Act::Cancel, "esc", "close")],
                        )
                    }
                    Step::Issues => {
                        field = Some(out.input(&new.text, new.at));
                        out.0.push(Line::default());
                        let issues = app.issue_choices(new);
                        let from = window(new.selected, issues.len(), room);
                        for (i, issue) in issues.iter().enumerate().skip(from).take(room) {
                            picks.push((out.0.len(), i));
                            out.0.push(issue_line(new, issue, i, inner));
                        }
                        let read = app.issues.get(&new.repo);
                        let all = read.and_then(|r| r["items"].as_array());
                        out.fill(all.map_or(0, Vec::len).min(room), issues.len());
                        let said = read.map(|r| issues_note(r, issues.is_empty()));
                        let said = said.as_ref().map(|s| s.as_deref().map_err(|why| *why));
                        out.note(app.frame, said, "its open issues", false);
                        let marked = match new.marked.len() {
                            0 => String::new(),
                            n => format!(", {n} marked"),
                        };
                        (
                            format!("New work in {}{}{marked}", new.repo, on(app, &new.machine)),
                            &[
                                (Act::Confirm, "↵", "send"),
                                (Act::Mark, "tab", "mark"),
                                (Act::Write, "ctrl-t", "write it instead"),
                                (Act::Cancel, "esc", "back"),
                            ],
                        )
                    }
                    Step::Label => {
                        for (i, key) in new.marked.iter().take(room).enumerate() {
                            let label = if i == 0 { "Sends" } else { "" };
                            out.field(label, &format!("{key}  {}", app.title(key)));
                        }
                        if let Some(more @ 1..) = new.marked.len().checked_sub(room) {
                            out.field("", &format!("and {more} more"));
                        }
                        let why = match app.level(&new.repo, &new.machine) {
                            Some(level) => (level.holds(&new.repo, None))
                                .map(|why| with_key(why) + ", once they are in the Queue"),
                            None => Some("Its level was not read yet: they may not start".into()),
                        };
                        if let Some(why) = why {
                            out.field("Then", &why);
                        }
                        out.gap();
                        out.0.push(Line::raw("A label to group them by, or none"));
                        field = Some(out.input(&new.text, new.at));
                        (
                            format!("Send to the queue{}", on(app, &new.machine)),
                            &[(Act::Confirm, "↵", "send"), (Act::Cancel, "esc", "back")],
                        )
                    }
                    Step::Write => {
                        let what = "What should change, in your words? The repo's orchestrator \
                                        drafts the issues and files none before you say yes.";
                        out.0.extend(wrap(what, inner).into_iter().map(Line::raw));
                        out.gap();
                        field = Some(out.input(&new.text, new.at));
                        (
                            format!("New work in {}{}", new.repo, on(app, &new.machine)),
                            match app.opens_orchestrator() {
                                true => &[
                                    (Act::Write, "ctrl-t", "start one in Herdr and send it this"),
                                    (Act::Confirm, "↵", "send again"),
                                    (Act::Cancel, "esc", "back"),
                                ],
                                false => {
                                    &[(Act::Confirm, "↵", "send"), (Act::Cancel, "esc", "back")]
                                }
                            },
                        )
                    }
                }
            }
            Dialog::Remove { machine, key } => {
                out.strong("", app.title(key));
                out.field("", "It leaves the queue. The issue itself stays open.");
                (
                    format!(
                        "Remove {key}{}?",
                        on(app, machine.as_deref().unwrap_or(&app.machine))
                    ),
                    &[
                        (Act::Confirm, "y", "remove"),
                        (Act::Cancel, "esc", "cancel"),
                    ],
                )
            }
            Dialog::FullSend { row } => {
                let title = match row["work_id"].is_null() {
                    true => app.title(str(row, "key")),
                    false => str(row, "title"),
                };
                out.strong("", title);
                for text in FULL_SEND {
                    out.gap();
                    out.field("", text);
                }
                (
                    format!(
                        "Turn full send on for {}{}?",
                        key(row),
                        on(app, str(row, "machine"))
                    ),
                    &[
                        (Act::Confirm, "y", "turn on"),
                        (Act::Cancel, "esc", "cancel"),
                    ],
                )
            }
            Dialog::Bot { act, machine, id } => {
                let (title, what, buttons): (_, _, &[_]) = match *act {
                    "run" => (
                        "Run",
                        "It starts now, whatever its schedule says.",
                        &[
                            (Act::Confirm, "y", "run now"),
                            (Act::Cancel, "esc", "cancel"),
                        ],
                    ),
                    "pause" => (
                        "Pause",
                        "It starts no more until you resume it.",
                        &[(Act::Confirm, "y", "pause"), (Act::Cancel, "esc", "cancel")],
                    ),
                    _ => (
                        "Resume",
                        "It starts by its schedule again.",
                        &[
                            (Act::Confirm, "y", "resume"),
                            (Act::Cancel, "esc", "cancel"),
                        ],
                    ),
                };
                out.field("", what);
                let machine = machine.as_deref().unwrap_or(&app.machine);
                (format!("{title} {id}{}?", on(app, machine)), buttons)
            }
            Dialog::Limits {
                rows,
                selected,
                levels,
            } => {
                let room = usize::from(area.height).saturating_sub(9).max(1);
                let from = window(*selected, rows.len(), room);
                for (i, row) in rows.iter().enumerate().skip(from).take(room) {
                    picks.push((out.0.len(), i));
                    let paused = app.is_paused(&row.machine);
                    let name = match &row.repo {
                        Some(repo) if *levels => {
                            let paused = match app.orchestrator_paused(repo, &row.machine) {
                                true => ", paused",
                                false => "",
                            };
                            format!("{repo}{}{paused}", on(app, &row.machine))
                        }
                        Some(repo) => format!("  {repo}"),
                        None if paused => format!("{}, paused", app.machine_name(&row.machine)),
                        None => app.machine_name(&row.machine).into(),
                    };
                    let (now, on) = (row.now, i == *selected);
                    let now = match now {
                        Some(n) if *levels => Level::NAMES[n as usize].into(),
                        Some(n) => n.to_string(),
                        None => "no limit".into(),
                    };
                    let style = if row.now == row.was {
                        Style::new()
                    } else {
                        BOLD
                    };
                    let arrows = if on { ["◂", "▸"] } else { [" ", " "] };
                    out.0.push(Line::from(vec![
                        pointer(on),
                        cell(&name, inner.saturating_sub(15), Style::new()),
                        arrows[0].fg(ACCENT),
                        Span::styled(format!("{now:^10}"), style),
                        arrows[1].fg(ACCENT),
                    ]));
                }
                if *levels {
                    out.gap();
                    for what in [
                        "off: nothing runs by itself",
                        "watch: its orchestrator looks after the running lanes",
                        "auto: and queued issues are planned and started",
                        "p: its orchestrator does nothing by itself until p again",
                    ] {
                        out.0.push(Line::raw(what));
                    }
                }
                match levels {
                    true => (
                        "What runs by itself".into(),
                        &[
                            (Act::Fewer, "←", "less"),
                            (Act::More, "→", "more"),
                            (Act::Pause, "p", "pause or resume"),
                            (Act::Confirm, "↵", "save"),
                            (Act::Cancel, "esc", "cancel"),
                        ],
                    ),
                    false => (
                        "Lanes at once".into(),
                        &[
                            (Act::Fewer, "←", "fewer"),
                            (Act::More, "→", "more"),
                            (Act::Pause, "p", "pause or resume"),
                            (Act::Confirm, "↵", "save"),
                            (Act::Cancel, "esc", "cancel"),
                        ],
                    ),
                }
            }
            Dialog::Merge { row, lane } => {
                let handoff = &lane["handoff"]["handoff"];
                out.strong(
                    "",
                    "This squash-merges the PR on GitHub. It cannot be undone.",
                );
                let commit = str(handoff, "commit");
                out.field("Commit", short(commit));
                full_send(&mut out, lane);
                match app.story() {
                    Some(Ok(LaneStory {
                        merge_page: Some(page),
                        ..
                    })) => before_merge(&mut out, page, commit, app.github.as_deref()),
                    read => {
                        let why = match read {
                            None => "Reading what was checked".into(),
                            Some(Ok(_)) => {
                                "Its chaperone is older: what was checked is not shown".into()
                            }
                            Some(Err(why)) => format!("What was checked cannot be read: {why}"),
                        };
                        out.point("?".fg(NEEDS), &why, Style::new());
                        out.0.extend(self.item(app, row, inner));
                    }
                }
                (
                    format!("Merge {}{}?", str(row, "pr"), on(app, str(row, "machine"))),
                    &[
                        (Act::Confirm, "y", "merge"),
                        (Act::Approve, "a", "let the orchestrator merge"),
                        (Act::Cancel, "esc", "cancel"),
                    ],
                )
            }
        };
        if let Some(why) = &app.error {
            out.gap();
            let lines = wrap(&clean(why), inner.saturating_sub(2))
                .into_iter()
                .enumerate();
            out.0.extend(lines.map(|(i, l)| {
                Line::from(vec![if i == 0 { "! " } else { "  " }.fg(BAD), l.into()])
            }));
        }
        let height = (out.0.len() as u16 + 4).min(area.height);
        let place = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 3,
            width,
            height,
        );
        Clear.render(place, self.buf);
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(ACCENT))
            .title(Line::from(format!(" {} ", clean(&title))).style(BOLD))
            .render(place, self.buf);
        let body = place.inner(ratatui::layout::Margin::new(2, 1));
        let text = Rect {
            height: body.height.saturating_sub(2),
            ..body
        };
        let top = if field.is_some() {
            usize::MAX
        } else {
            self.dialog_top
        };
        let end = out.0.len().saturating_sub(text.height.into());
        let top = top.min(end);
        self.dialog_top = top;
        self.text(text, &out.0, top);
        if top < end {
            let y = body.bottom().saturating_sub(2);
            let more = Span::raw("↓ more");
            self.line(
                Rect::new(body.x, y, body.width, 1).intersection(body),
                vec![more],
            );
        }
        let chosen = match dialog {
            Dialog::New(new) => Some(new.selected),
            Dialog::Limits { selected, .. } => Some(*selected),
            _ => None,
        };
        for (line, at) in picks {
            if let Some(row) = line.checked_sub(top).and_then(|n| text.rows().nth(n)) {
                if chosen == Some(at) {
                    self.buf.set_style(row, self.theme.selected());
                }
                self.hit(row, Act::Pick(at));
            }
        }
        let foot = Rect {
            y: body.bottom().saturating_sub(1),
            height: body.height.min(1),
            ..body
        };
        if app.busy {
            let working = match dialog {
                Dialog::Merge { .. } => {
                    " Working: if the base moved, it is built with the PR first"
                }
                _ => " Working",
            };
            let busy = vec![spinner(app.frame).fg(ACCENT), working.into()];
            self.line(foot, busy);
            return None;
        }
        let mut x = foot.x;
        for (act, shown, short) in buttons {
            let spans = vec![Span::styled(*shown, BOLD), Span::raw(format!(" {short}"))];
            let place = Rect {
                x,
                width: foot.right().saturating_sub(x),
                ..foot
            };
            let width = self.line(place, spans);
            self.hit(Rect { width, ..place }, *act);
            x += width + 3;
        }
        let (line, x) = field?;
        let y = text.y + line.checked_sub(top)? as u16;
        (y < text.bottom()).then(|| Position::new(text.x + x, y))
    }
}

fn panel(app: &App, pane: Pane, first: usize, keys: bool) -> Panel<'_> {
    let all = app.pane(pane);
    let send = ". Press n to send work to the queue";
    let (name, opens, none) = match pane {
        Pane::Needs => (
            "Needs you",
            "1 opens Inbox",
            none_of(app, "Nothing needs you", ""),
        ),
        Pane::Lanes => (
            "Lanes",
            "2 opens Lanes",
            none_of(app, "No lane is running", send),
        ),
        Pane::Queue => (
            "Next in the queue",
            "3 opens Queue",
            none_of(app, "The queue is empty", send),
        ),
        Pane::Accounts => {
            let none = match (&app.plans_error, &app.plans) {
                (Some(why), _) => why.clone(),
                (None, Some(_)) => "plans.toml lists no account".into(),
                (None, None) => "Reading the accounts".into(),
            };
            ("Accounts", "4 opens Usage", none)
        }
        Pane::Merged => ("Merged today", "", none_of(app, "Nothing merged yet", "")),
        Pane::Machines => ("Machines and orchestrators", "", String::new()),
    };
    let on = app.selected().checked_sub(first);
    let on = on.filter(|on| *on < all.len().max(1));
    Panel {
        pane,
        name,
        opens,
        none,
        all,
        rows: Vec::new(),
        first,
        on: on.map(|on| (on, keys)),
    }
}

fn panel_row(app: &App, pane: Pane, r: &Value) -> PanelRow {
    let texts = |texts: [&str; 4]| texts.map(String::from);
    let ((symbol, style), row) = match pane {
        Pane::Needs => {
            let asks = marked(app, r, asks(r));
            let row = texts([&key_at(app, r), &asks, group(r), &since(app, r)]);
            (state(Some(r), None, app.frame), row)
        }
        Pane::Lanes => {
            let waiting = lane_id(r).and_then(|l| app.waiting(l));
            let last = age(str(r, "last_activity_at"));
            let title = marked(app, r, str(r, "title"));
            let row = texts([&key_at(app, r), &title, &step(r), &last]);
            (state(waiting, Some(r), app.frame), row)
        }
        Pane::Queue => {
            let row = match app.title(str(r, "key")) {
                "" => texts([&key_at(app, r), &marked(app, r, waits_short(r)), "", ""]),
                title => texts([&key_at(app, r), &marked(app, r, title), waits_short(r), ""]),
            };
            (queue_state(r), row)
        }
        Pane::Accounts => account(app, r),
        Pane::Merged => {
            let at = age(str(r, "merged_at"));
            let row = texts([&key_at(app, r), str(r, "title"), "", &at]);
            (("✓", Style::new().fg(GOOD)), row)
        }
        Pane::Machines if r["group"] == "repo" => {
            let row = texts([&key_at(app, r), str(r, "says"), "", ""]);
            (("·", Style::new()), row)
        }
        Pane::Machines if r["group"] == "bots" => {
            let mut says = format!("{} running now, {} failed", r["running"], r["failed"]);
            let unread = r["unread"].as_object().into_iter().flatten();
            // GitHub says what became of a run, not what these count.
            let unread: Vec<&str> = (unread.map(|(name, _)| &**name))
                .filter(|name| *name != "GitHub")
                .collect();
            if !unread.is_empty() {
                says += &format!(". Not read: {}", unread.join(", "));
            }
            let symbol = match r["failed"] == 0 && unread.is_empty() {
                true => (" ", Style::new()),
                false => ("!", Style::new().fg(BAD)),
            };
            (symbol, texts(["bots", &says, &read_since(r, now()), ""]))
        }
        Pane::Machines => {
            let (symbol, says) = machine_says(app, str(r, "machine"));
            return (symbol, texts([app.machine_of(r), &says, "", ""]));
        }
    };
    (Span::styled(symbol, style), row)
}

fn account_name(row: &Value) -> String {
    match row["name"].as_str() {
        Some(name) => format!("{} {name}", str(row, "tool")),
        None if row["tool"].is_null() => "not reached".into(),
        None => format!("{} (not listed)", str(row, "tool")),
    }
}

fn left_mark(left: f64) -> (&'static str, Style) {
    match left {
        ..=10.0 => ("!", Style::new().fg(BAD)),
        ..=25.0 => ("▾", Style::new().fg(NEEDS)),
        _ => (" ", Style::new().fg(ACCENT)),
    }
}

fn account(app: &App, row: &Value) -> ((&'static str, Style), [String; 4]) {
    let mut least: Option<(f64, Option<String>)> = None;
    let mut says = Vec::new();
    for w in row["windows"].as_array().into_iter().flatten() {
        let (name, resets) = (str(w, "name"), w["resets_at"].as_str());
        let when = resets.and_then(until);
        if resets.is_some() && when.is_none() {
            says.push(format!("{name} has reset since"));
            continue;
        }
        let left = w["left_percent"].as_f64().unwrap_or(0.0);
        says.push(format!("{name} {left:.0}% left"));
        if least.as_ref().is_none_or(|(l, _)| left < *l) {
            least = Some((left, when));
        }
    }
    let mut says = says.join(", ");
    if says.is_empty() {
        says = "not read yet: 4 reads it".into();
    }
    let mark = match (row["error"].as_str(), &least) {
        (Some(why), _) => {
            says = match row["read_at"].is_null() {
                true => why.into(),
                false => format!("{says}. Not read again: {why}"),
            };
            ("!", Style::new().fg(BAD))
        }
        (None, Some((left, _))) => left_mark(*left),
        (None, None) => ("○", Style::new()),
    };
    let all = app.plans.iter().flatten();
    let mut machines = all.map(|r| str(r, "machine"));
    let machine = str(row, "machine");
    let name = match machines.all(|m| m == machine) {
        _ if row["tool"].is_null() => machine.into(),
        true => account_name(row),
        false => format!("{machine}:{}", account_name(row)),
    };
    let resets = least.and_then(|(_, when)| when);
    let resets = resets.map_or(String::new(), |when| format!("resets in {when}"));
    let read = row["read_at"].as_str().map_or(String::new(), age);
    (mark, [name, says, resets, read])
}

impl Panel<'_> {
    fn show(&mut self, app: &App, from: usize, room: usize) {
        let shown = self.all.iter().skip(from).take(room);
        self.rows = shown.map(|r| panel_row(app, self.pane, r)).collect();
    }

    fn whole(&self, width: usize, room: usize) -> usize {
        let rows = self.grid(width, room, |_| usize::MAX);
        rows.iter().map(Vec::len).sum()
    }

    fn lines(&self, width: usize, room: usize) -> Vec<Vec<Vec<Span<'static>>>> {
        if self.rows.len() >= room {
            return self.grid(width, room, |_| 1);
        }
        let whole = self.grid(width, room, |_| usize::MAX);
        let wants: Vec<_> = whole.iter().map(|row| [1, row.len()]).collect();
        let given = by_turns(room, &wants);
        self.grid(width, room, |row| given[row])
    }

    fn grid(
        &self,
        width: usize,
        room: usize,
        most: impl Fn(usize) -> usize,
    ) -> Vec<Vec<Vec<Span<'static>>>> {
        let none = [(" ".into(), ["", &self.none, "", ""].map(String::from))];
        let rows = match self.rows.is_empty() {
            true => &none[..],
            false => &self.rows,
        };
        let widest = |at: usize| {
            let widths = rows.iter().map(|r| Span::raw(&*r.1[at]).width());
            match widths.max().unwrap_or(0) {
                0 => 0,
                n => n + 2,
            }
        };
        let name = widest(0).min(width / 2);
        let last = widest(3);
        let free = width.saturating_sub(3 + name + last);
        let text = share(free, widest(1), widest(2));
        let row = |(at, (symbol, [a, b, c, d])): (usize, &PanelRow)| {
            let most = most(at);
            let d = format!("{d:>0$}", last.saturating_sub(2));
            let columns = [
                (&**a, name, most),
                (b, text, most),
                (c, free - text, most),
                (&d, last, 1),
            ];
            let lines = grid(&columns, 2).into_iter().enumerate();
            let marked = lines.map(|(n, line)| {
                let mark = if n == 0 { symbol.clone() } else { " ".into() };
                [vec![" ".into(), mark, " ".into()], line].concat()
            });
            marked.collect()
        };
        rows.iter().take(room).enumerate().map(row).collect()
    }
}

struct Prose(Vec<Line<'static>>, usize);

const LABEL: usize = 12;

impl Prose {
    fn new(width: usize) -> Prose {
        Prose(Vec::new(), width)
    }

    fn gap(&mut self) {
        if !self.0.is_empty() {
            self.0.push(Line::default());
        }
    }

    fn head(&mut self, name: &str) {
        self.gap();
        let name = Span::styled(name.to_string(), BOLD);
        self.0.push(Line::from(name));
    }

    fn field(&mut self, label: &str, text: &str) {
        self.styled(label, text, Style::new());
    }

    fn strong(&mut self, label: &str, text: &str) {
        self.styled(label, text, BOLD);
    }

    fn styled(&mut self, label: &str, text: &str, style: Style) {
        if text.trim().is_empty() {
            return;
        }
        for (i, line) in wrap(&clean(text), self.1.saturating_sub(LABEL))
            .into_iter()
            .enumerate()
        {
            let label = if i == 0 { label } else { "" };
            let label = Span::raw(format!("{label:<LABEL$}"));
            self.0
                .push(Line::from(vec![label, Span::styled(line, style)]));
        }
    }

    /// The text field, and the line and column of its cursor.
    fn input(&mut self, text: &[char], at: usize) -> (usize, u16) {
        let line: String = text.iter().collect();
        let (mut before, mut cursor) = (at, (self.0.len(), 0));
        for (i, l) in hard_wrap(&line, self.1.saturating_sub(2))
            .into_iter()
            .enumerate()
        {
            if i == 0 || before > 0 {
                let typed: String = l.chars().take(before).collect();
                cursor = (self.0.len(), Span::raw(typed).width() as u16 + 2);
                before = before.saturating_sub(l.chars().count());
            }
            let mark = if i == 0 { "❯ " } else { "  " };
            self.0.push(Line::from(vec![mark.fg(ACCENT), l.into()]));
        }
        cursor
    }

    /// Keeps a picker's height while a search leaves fewer than its `most` rows.
    fn fill(&mut self, most: usize, shown: usize) {
        let blank = most.saturating_sub(shown);
        self.0.extend(vec![Line::default(); blank]);
    }

    /// Under a picker's rows: that they are still being read, why they could
    /// not be, that nothing matches, or `said`.
    fn note(&mut self, frame: usize, read: Option<Result<&str, &str>>, what: &str, empty: bool) {
        let (mark, text) = match read {
            None => (spinner(frame).fg(ACCENT), format!("Reading {what}")),
            Some(Err(why)) => ("!".fg(BAD), format!("Could not read {what}: {why}")),
            Some(Ok("")) if empty => (" ".into(), "No match".into()),
            Some(Ok(said)) => (" ".into(), said.into()),
        };
        if !text.is_empty() {
            self.0.push(Line::default());
            self.point(mark, &text, Style::new());
        }
    }

    fn list(&mut self, label: &str, items: &Value) {
        for (i, item) in items.as_array().into_iter().flatten().enumerate() {
            let text = format!("- {}", item.as_str().unwrap_or_default());
            self.field(if i == 0 { label } else { "" }, &text);
        }
    }

    fn point(&mut self, symbol: Span<'static>, text: &str, style: Style) {
        for (i, line) in wrap(&clean(text), self.1.saturating_sub(2))
            .into_iter()
            .enumerate()
        {
            let mark = if i == 0 { symbol.clone() } else { " ".into() };
            self.0.push(Line::from(vec![
                mark,
                " ".into(),
                Span::styled(line, style),
            ]));
        }
    }
}

fn page_read(app: &App) -> String {
    let page = app.page.as_ref().and_then(|id| app.pages.get(id));
    let Some((page, (_, at))) = page.and_then(|p| Some((p, p.story.as_ref()?))) else {
        return String::new();
    };
    let why = page.error.as_ref().map(|e| format!(", then {e}"));
    format!(
        "{} ago{}",
        span(at.elapsed().as_secs()),
        why.unwrap_or_default()
    )
}

fn before_merge(out: &mut Prose, page: &MergePage, commit: &str, github: Option<&[Vec<Point>]>) {
    out.strong("Who", &page.merges.said());
    if !page.head.as_deref().is_some_and(|h| h.starts_with(commit)) {
        let moved = "the lane handed off another commit since: esc, then m again";
        out.point("!".fg(BAD), moved, Style::new());
    }
    for s in &page.sections {
        out.head(&s.name);
        let read = GITHUB.iter().position(|name| *name == s.name);
        let rows = match (read, github) {
            (Some(_), None) => &[Point::new(Mark::Unchecked, "reading GitHub")][..],
            (Some(at), Some(read)) => read.get(at).map_or(&s.rows[..], |rows| rows),
            _ => &s.rows,
        };
        for r in rows {
            let color = match r.mark {
                Mark::Ok => GOOD,
                Mark::Bad => BAD,
                Mark::Unchecked => NEEDS,
                Mark::Note => Color::Reset,
            };
            out.point(symbol(r.mark).fg(color), &r.text, Style::new());
        }
    }
}

fn facts(out: &mut Prose, s: &LaneStory, lane: Option<&Value>) {
    let w = &s.item;
    let or = |v: &Option<String>| v.clone().unwrap_or_default();
    let round = s
        .progress
        .review_round
        .map_or(String::new(), |n| format!(", round {n}"));
    let last = age(&s.progress.last_activity_at);
    let quiet = lane.and_then(|l| l["quiet_since"].as_str());
    let quiet = quiet.map_or(String::new(), |at| format!("quiet {}, its last: ", age(at)));
    out.field(
        "Step",
        &format!("{quiet}{}{round}, last active {last}", s.progress.step),
    );
    if let Some(check) = &s.progress.running_check {
        out.field("Working", &format!("its {check} is running"));
    }
    out.field("Repo", &or(&w.repo_slug));
    out.field("PR", &or(&w.pr_ref));
    if let Some(at) = &s.page.merged_at {
        out.field("Merged", &format!("{} ago", age(at)));
    } else if let Some(page) = &s.merge_page {
        out.field("Merge", &page.merges.said());
    }
    if let Some(lane) = lane {
        full_send(out, lane);
    }
    if !s.ready {
        out.field("Not ready", &or(&s.ready_reason));
    }
    let next = or(&w.next_action);
    let next = work::waits_for(&w.status, w.blocker.as_deref(), &next);
    out.field("Next", &next);
    out.field("Model", &lane.map_or(String::new(), model));
    out.field("Account", &or(&w.account));
    out.field("Branch", &or(&w.branch));
    if s.started_at.is_some() {
        out.field("Started", &started(s, local));
    }
    if s.tokens["total"].is_object() {
        let tokens = new_cached_total(&s.tokens["total"]);
        out.field("Tokens", &spent(tokens, count));
        out.field("", COUNTED);
    }
}

fn prose(out: &mut Prose, s: &LaneStory) {
    if let Some(goal) = &s.goal {
        out.head("Goal");
        out.point(" ".into(), goal, Style::new());
    }
    if !s.questions.is_empty() {
        out.head("Questions");
    }
    for q in &s.questions {
        let mark = if q.open { "?".fg(NEEDS) } else { "·".into() };
        out.point(mark, &q.question, Style::new());
        for answer in &q.answers {
            out.point(" ".into(), &format!("↳ {answer}"), Style::new());
        }
    }
    if !s.findings.is_empty() {
        out.head("Findings");
    }
    for f in &s.findings {
        let became = f.outcome.as_ref().unwrap_or(&f.status);
        let mark = match became.as_str() {
            _ if f.blocks => "!".fg(BAD),
            "fixed" => "✓".fg(GOOD),
            _ => "·".into(),
        };
        out.point(mark, &f.title, Style::new());
        let line = f.line.map_or(String::new(), |n| format!(":{n}"));
        let place = f
            .path
            .as_ref()
            .map_or(String::new(), |p| format!(", {p}{line}"));
        let reason = f
            .reason
            .as_ref()
            .map_or(String::new(), |r| format!(": {r}"));
        out.point(
            " ".into(),
            &format!("{}, {became}{place}{reason}", f.severity),
            Style::new(),
        );
    }
    if !s.decisions.is_empty() {
        out.head("Decisions");
    }
    for d in &s.decisions {
        out.point("·".into(), d, Style::new());
    }
}

fn checks(out: &mut Prose, s: &LaneStory) {
    if !s.checks.is_empty() {
        out.head("Checks");
    }
    for cost in &s.costs {
        out.point("·".into(), cost, Style::new());
    }
    for c in s.checks.iter().rev() {
        let said = [&c.decision, &c.result, &c.outcome]
            .into_iter()
            .flatten()
            .next();
        let said = said.map_or("?", String::as_str);
        let mark = match said {
            "yes" | "pass" => "✓".fg(GOOD),
            "no" | "fail" => "!".fg(BAD),
            _ if c.exit.is_some_and(|n| n != 0) => "!".fg(BAD),
            _ => "·".into(),
        };
        let name = c.check.as_deref().unwrap_or("?");
        let head = short(c.head_sha.as_deref().unwrap_or_default());
        let found = c.findings.map_or(String::new(), |n| format!(", {n} found"));
        out.point(
            mark,
            &format!("{name:<13} {head:<7} {:>4}  {said}{found}", age(&c.at)),
            Style::new(),
        );
    }
}

fn plan(out: &mut Prose, s: &LaneStory) {
    let Some(plan) = &s.plan else {
        return;
    };
    out.head("Plan");
    let text = match (&plan.text, &plan.error) {
        (Some(text), _) => text.clone(),
        (None, why) => format!("It cannot be read: {}", why.clone().unwrap_or_default()),
    };
    for line in text.lines() {
        out.point(" ".into(), line, Style::new());
    }
}

fn state(waiting: Option<&Value>, lane: Option<&Value>, frame: usize) -> (&'static str, Style) {
    match waiting.map(|r| (str(r, "group"), needs_owner(r))) {
        Some(("question", true)) => ("?", BOLD.fg(NEEDS)),
        Some(("ready", _)) => ("✓", BOLD.fg(GOOD)),
        Some(("blocked" | "queue", _)) => ("!", BOLD.fg(BAD)),
        Some(("repo", _)) => ("·", Style::new()),
        _ if lane.is_some_and(works) => (spinner(frame), Style::new().fg(ACCENT)),
        Some(("question" | "choice", _)) => ("·", Style::new()),
        _ => ("○", Style::new()),
    }
}

fn queue_state(item: &Value) -> (&'static str, Style) {
    if item["stage"] == "question" {
        return ("?", BOLD.fg(NEEDS));
    }
    match item["waiting"].as_str() {
        None => ("▸", BOLD.fg(GOOD)),
        Some(why) if why.starts_with("its start failed") => ("!", BOLD.fg(BAD)),
        Some(_) => ("·", Style::new()),
    }
}

fn at_work(lane: &&Value) -> bool {
    lane["waits_for_merge"] != true
}

fn running(queue: &Value) -> (usize, String) {
    let lanes = queue["running"].as_array().map_or(&[][..], Vec::as_slice);
    let working = lanes.iter().filter(at_work).count();
    let waiting = match lanes.len() - working {
        0 => String::new(),
        n => format!(", {n} waiting for a merge"),
    };
    (working, waiting)
}

/// Another's queue is read only while Queue is open, so show its last reading.
fn machine_says(app: &App, machine: &str) -> (Span<'static>, String) {
    if let Some(read) = app.read().get(machine) {
        let lanes = app.data.iter().flat_map(|d| &d.lanes);
        let open = lanes.filter(|l| l["machine"] == machine).count();
        let symbol = if read_whole(read) {
            " ".into()
        } else {
            "!".fg(BAD)
        };
        let open = match read["age_secs"].is_u64() {
            true => format!(
                "{open} open lane{}, read ",
                if open == 1 { "" } else { "s" }
            ),
            false => String::new(),
        };
        return (symbol, open + &read_at(read));
    }
    let queue = app.state(machine);
    let (working, waiting) = running(queue);
    let lanes = format!("{working} working{waiting}");
    match (
        queue["limits"]["machine"].as_u64(),
        queue["stopped"].as_str(),
    ) {
        _ if app.is_paused(machine) => ("‖".fg(NEEDS), format!("paused, no lane starts. {lanes}")),
        (None, _) => (
            "!".fg(BAD),
            format!("no limit is set, so no lane starts. {lanes}"),
        ),
        (_, Some(why)) => (
            "!".fg(BAD),
            format!("{lanes}. The last start failed: {why}"),
        ),
        (Some(n), None) => (
            " ".into(),
            format!("{working} of {n} lanes working{waiting}"),
        ),
    }
}

fn none_of(app: &App, none: &str, then: &str) -> String {
    match app.read().values().all(|r| read_whole(r)) {
        _ if app.filtered() => "No match".into(),
        true => format!("{none}{then}"),
        false => format!("{none} here, but not every machine was read"),
    }
}

fn merge_queue_read(read: &Value) -> String {
    let at = read["at"].as_u64();
    let at = at.map(|at| format!("read {} ago", span(now().saturating_sub(at))));
    let why = read["error"].as_str();
    let why = why.map(|why| match at {
        Some(_) => format!("not read again: {why}"),
        None => format!("not read: {why}"),
    });
    let cut = read["cut"].as_str().map(String::from);
    let said: Vec<String> = [at, cut, why].into_iter().flatten().collect();
    said.join(", ")
}

fn read_since(row: &Value, now: u64) -> String {
    let at = row["at"].as_u64().unwrap_or(now);
    format!("read {} ago", span(now.saturating_sub(at)))
}

fn bot_read(app: &App, bot: &Value, now: u64) -> String {
    format!("{}, {}", app.machine_of(bot), read_since(bot, now))
}

fn bot_name(bot: &Value) -> &str {
    bot["title"].as_str().unwrap_or(str(bot, "id"))
}

fn bot_now(bot: &Value) -> String {
    let mut now = Vec::new();
    if let Some(since) = bot["running"]["since"].as_str() {
        let on = bot["running"]["on"].as_str();
        let on = on.map_or(String::new(), |on| format!(" on {on}"));
        now.push(format!("running {}{on}", age(since)));
    }
    let held = [("paused", "paused"), ("stopped", "stopped by its limit")];
    let held = held.iter().filter(|(is, _)| bot[is] == true);
    now.extend(held.map(|(_, said)| said.to_string()));
    match now.is_empty() {
        true => "not running".into(),
        false => now.join(", "),
    }
}

fn bot_next(bot: &Value) -> String {
    match bot["next_run_at"].as_str() {
        Some(at) => until(at).map_or("due".into(), |when| format!("in {when}")),
        None => String::new(),
    }
}

fn bot_tokens(bot: &Value) -> String {
    let n = |k: &str| bot[k].as_i64().map(count);
    match (n("tokens_today"), n("token_limit")) {
        (used, Some(limit)) => format!("{} of {limit}", used.unwrap_or("?".into())),
        (used, None) => used.unwrap_or_default(),
    }
}

fn ran(run: &Value) -> String {
    let failed = if run["ok"] == true { "" } else { ", failed" };
    format!("{}{failed}: {}", ago(str(run, "at")), str(run, "result"))
}

fn bot_item(app: &App, bot: &Value, width: usize) -> Vec<Line<'static>> {
    let mut out = Prose::new(width);
    let id = str(bot, "id");
    match bot["title"].as_str() {
        Some(title) => out.strong("Bot", &format!("{id}  {title}")),
        None => out.strong("Bot", id),
    }
    out.field("Now", &bot_now(bot));
    out.field("Next run", &bot_next(bot));
    match bot_tokens(bot) {
        none if none.is_empty() => {}
        tokens => out.field("Tokens", &format!("{tokens} today")),
    }
    out.field("Machine", &bot_read(app, bot, now()));
    out.head("Last runs");
    let runs = bot["runs"].as_array().map_or(&[][..], Vec::as_slice);
    if runs.is_empty() {
        out.point(" ".into(), "It never ran", Style::new());
    }
    for run in runs {
        let mark = match run["ok"] == true {
            true => "✓".fg(GOOD),
            false => "!".fg(BAD),
        };
        out.point(mark, &ran(run), Style::new());
        if let Some(said) = run["said"].as_str() {
            out.point(" ".into(), &format!("said: {said}"), Style::new());
        }
        if let Some(opened) = run["opened"].as_str() {
            let became = run["became"]
                .as_str()
                .unwrap_or("what became of it is not known");
            out.point(
                " ".into(),
                &format!("opened {opened}: {became}"),
                Style::new(),
            );
        }
    }
    out.0
}

fn waits_in_queue(item: &Value) -> &str {
    match item["waiting"].is_null() {
        true => "nothing: it starts next",
        false => str(item, "says"),
    }
}

fn waits_short(item: &Value) -> &str {
    let (repo, waits) = (str(item, "repo"), waits_in_queue(item));
    let owner = &repo[..repo.find('/').map_or(0, |at| at + 1)];
    waits.strip_prefix(owner).unwrap_or(waits)
}

/// The first of `len` rows to show so that `selected` is among the `room` shown.
fn window(selected: usize, len: usize, room: usize) -> usize {
    let most = len.saturating_sub(room);
    selected.saturating_sub(room / 2).min(most)
}

fn pointer(on: bool) -> Span<'static> {
    if on { "▌ ".fg(ACCENT) } else { "  ".into() }
}

fn issue_line(new: &New, issue: &Issue, at: usize, width: usize) -> Line<'static> {
    let marked = new.marked.contains(&issue.key);
    let (mark, style) = match (marked, issue.taken) {
        (true, _) => ("✓ ".fg(GOOD), BOLD),
        (_, Some(_)) => ("· ".into(), Style::new()),
        _ => ("  ".into(), Style::new()),
    };
    let number = issue
        .key
        .find('#')
        .map_or(&issue.key[..], |n| &issue.key[n..]);
    let about = issue.taken.unwrap_or(&issue.about);
    let side = if width >= 90 { 28 } else { 16 };
    Line::from(vec![
        pointer(at == new.selected),
        mark,
        fit(number, 11, 1, Style::new()),
        cell(&issue.title, width.saturating_sub(16 + side), style),
        " ".into(),
        cell(about, side, Style::new()),
    ])
}

fn issues_note(read: &Value, none_shown: bool) -> Result<String, &str> {
    if let Some(why) = read["error"].as_str() {
        return Err(why);
    }
    let mut notes = Vec::new();
    if none_shown {
        notes.push("No open issue has this. A key typed in full can be sent too".into());
    }
    if read["cut"] == true {
        let n = read["items"].as_array().map_or(0, Vec::len);
        notes.push(match str(read, "source") {
            "github" => format!("The newest {n}. Type the number of an older one"),
            _ => format!("Only {n} are listed. Type the number of another"),
        });
    }
    if let ("stale", Some(secs)) = (str(read, "status"), read["age_secs"].as_u64()) {
        let ago = span(secs);
        notes.push(format!(
            "Linear as of {ago} ago: the daisy app reads it while it is open"
        ));
    }
    Ok(notes.join(". "))
}

fn state_name(row: &Value) -> &'static str {
    match str(row, "state") {
        "blocked" => "Blocked",
        "stopped" => "Stopped",
        "red CI" => "Red CI",
        "open risk" => "Open risk",
        "quiet" => "Quiet",
        "not starting" => "Not started",
        "restarting" => "Restarting",
        "paused" => "Paused",
        "not cleaned up" => "Not cleaned up",
        "no orchestrator" => "Not open",
        "not woken" => "Not woken",
        "not read" => "Not read",
        _ => "Needs you",
    }
}

fn group(row: &Value) -> &'static str {
    match (str(row, "group"), str(row, "state")) {
        ("question", "open") if row["to"] == "orchestrator" => "With the orchestrator",
        ("question", "open") => "Questions",
        ("question", _) => "Answered, not yet read",
        ("choice", "overruled") => "Chosen for you, overruled",
        ("choice", _) => "Chosen for you",
        ("ready", MERGING) => "In the merge queue",
        ("ready", suites::WAITS) => "Waits for a Mac",
        ("ready", _) => "Ready to merge",
        ("queue", "not read") => "Merge queue not read",
        ("queue", "restarting") => "Orchestrator restarting",
        ("queue", "paused") => "Orchestrator paused",
        ("queue", "no orchestrator") => "No orchestrator",
        ("queue", "not woken") => "Orchestrator not woken",
        ("queue", "account full") => "Claude account full",
        ("queue", "stopped") => "Stopped",
        ("repo", "looked after") => "Looked after",
        ("repo", "not known") => "Not known",
        ("repo", "not looked after") => "Not looked after",
        ("queue", "not starting") => "Queue stopped",
        ("blocked", "not cleaned up") => "Ended, not cleaned up",
        ("blocked", _) => "Stuck",
        _ => "Other",
    }
}

fn give_lines(entries: &mut Vec<Entry>, room: usize, needs: impl Fn(usize) -> usize) -> usize {
    let free = room.saturating_sub(entries.len());
    if free == 0 {
        return 1;
    }
    let need = |e: &Entry| match e {
        Entry::Row(i, _) => needs(*i),
        _ => 1,
    };
    let needs: Vec<usize> = entries.iter().map(need).collect();
    let more = |most: usize| needs.iter().map(|n| n.min(&most) - 1).sum::<usize>();
    let widest = needs.iter().copied().max().unwrap_or(1);
    let most = (2..=widest).rev().find(|most| more(*most) <= free);
    let most = most.unwrap_or(1);
    for at in (0..entries.len()).rev() {
        if let Entry::Row(i, _) = entries[at] {
            let rest = (1..needs[at].min(most)).map(|line| Entry::Row(i, line));
            entries.splice(at + 1..at + 1, rest);
        }
    }
    most
}

fn asks(row: &Value) -> &str {
    match str(row, "group") {
        "question" => str(row, "question"),
        "ready" if row["state"] == MERGING || row["state"] == suites::WAITS => str(row, "says"),
        "ready" if !row["order"].is_null() => str(row, "order"),
        "ready" => str(row, "title"),
        "choice" => str(row, "choice"),
        _ => str(row, "says"),
    }
}

fn handed_off(lane: &Value) -> String {
    let handoff = &lane["handoff"];
    match str(&handoff["handoff"], "summary") {
        "" => String::new(),
        said => format!("{}: {said}", age(str(handoff, "created_at"))),
    }
}

fn waits_for(row: &Value, waiting: Option<&Value>) -> String {
    let says =
        |w: &&Value| w["group"] == "blocked" || w["state"] == "open" || w["state"] == MERGING;
    if let Some(waiting) = waiting.filter(says) {
        return asks(waiting).into();
    }
    if checks_itself(row) || row["quiet_since"].is_string() {
        return str(row, "why").into();
    }
    if let Some(what) = row["waits_for"].as_str() {
        return what.into();
    }
    let next = str(row, "next_action");
    work::waits_for(str(row, "status"), row["blocker"].as_str(), next)
}

const SENT: &str = "»";

const FULL_SEND: [&str; 4] = [
    "The repo's orchestrator merges this lane at any risk once its checks pass, without asking you.",
    "It also answers the lane's questions, waives its findings, and grants its size and rechecks.",
    "In a repo where you merge every PR, each merge stays yours, and so does a finding on a high-risk lane.",
    "One-way questions stay yours too. It ends with the lane, and f turns it off at once.",
];

fn sent(row: &Value) -> bool {
    row["full_send"].is_object()
}

/// `text` of a row, after a sign when full send is on for its lane or item.
fn marked(app: &App, row: &Value, text: &str) -> String {
    let lane = lane_id(row).and_then(|l| app.lane(l));
    match sent(lane.unwrap_or(row)) {
        true => format!("{SENT} {text}"),
        false => text.into(),
    }
}

fn full_send(out: &mut Prose, row: &Value) {
    if sent(row) {
        let since = ago(str(&row["full_send"], "at"));
        out.strong("Full send", &format!("on, turned on {since}"));
    }
}

fn offered(app: &App, of_row: bool) -> impl Iterator<Item = &'static Key> {
    let named = KEYS.iter().filter(|k| !k.short.is_empty());
    named.filter(move |k| k.act.is_of_row() == of_row && app.offers(k.act))
}

fn add_keys(app: &App, entries: &mut Vec<Entry>) {
    let selected = |e: &Entry| matches!(e, Entry::Row(i, _) if *i == app.selected());
    if let Some(at) = entries.iter().position(selected) {
        entries.insert(at + 1, Entry::Keys);
    }
}

fn tall(entries: &[Entry], at: usize) -> usize {
    let more = entries[at + 1..].iter();
    1 + more
        .take_while(|e| matches!(e, Entry::Row(_, 1..) | Entry::Keys))
        .count()
}

fn grouped(rows: &[&Value], name: impl Fn(&Value) -> String) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut at = 0;
    for same in rows.chunk_by(|a, b| name(a) == name(b)) {
        if at > 0 {
            entries.push(Entry::Gap);
        }
        entries.push(Entry::Head(name(same[0]), same.len()));
        entries.extend((at..at + same.len()).map(|i| Entry::Row(i, 0)));
        at += same.len();
    }
    entries
}

/// `chaperone#490` for `Flexipie/chaperone#490`, a tracker key as it is.
fn key_of(row: &Value) -> String {
    let key = match (str(row, "key"), str(row, "repo")) {
        ("", "") if row["group"] == "queue" => "queue",
        ("", "") if row["group"] == "repo" => "its repos",
        ("", "") if row["work_id"].is_null() => "-",
        ("", repo) if row["work_id"].is_null() => repo,
        (key, _) => key,
    };
    match key.rsplit_once('/') {
        Some((_, name)) => name.into(),
        None if key.is_empty() => format!("work {}", row["work_id"]),
        None => key.into(),
    }
}

fn key(row: &Value) -> String {
    key_of(row)
}

fn on(app: &App, machine: &str) -> String {
    match machine == app.machine {
        true => String::new(),
        false => format!(" on {machine}"),
    }
}

fn key_of_lane(entry: &Value) -> String {
    match entry["work_id"].is_null() {
        true => String::new(),
        false => key_of(entry),
    }
}

/// The key, after the machine's name when it is another's.
fn key_at(app: &App, row: &Value) -> String {
    match str(row, "machine") {
        machine if machine != app.machine => format!("{machine}:{}", key(row)),
        _ => key(row),
    }
}

/// Whether nothing of a machine's rows can be missing but what is newer than
/// its last reading.
fn read_whole(read: &Value) -> bool {
    read["error"].is_null() && read["age_secs"].is_u64()
}

fn read_at(read: &Value) -> String {
    let at = match read["age_secs"].as_u64() {
        Some(secs) => format!("{} ago", span(secs)),
        None => "not read yet".into(),
    };
    match read["error"].as_str() {
        Some(why) => format!("{at} ({why})"),
        None => at,
    }
}

fn lane_key(row: &Value) -> &str {
    let key = str(row, "key");
    key.find('#').map_or(key, |at| &key[at..])
}

fn since(app: &App, row: &Value) -> String {
    let lane = || app.lane(lane_id(row)?).map(|l| str(l, "updated_at"));
    let at = row["asked_at"].as_str().or(row["chosen_at"].as_str());
    age(at.or_else(lane).unwrap_or_default())
}

fn step(row: &Value) -> String {
    if let Some(since) = row["quiet_since"].as_str() {
        return format!("quiet {}", age(since));
    }
    work::step_name(str(row, "step"), row["review_round"].as_i64())
}

fn model(row: &Value) -> String {
    str(row, "model").trim_start_matches("claude-").into()
}

fn clean(text: &str) -> String {
    let safe = |c| {
        if chaperone_core::checks::line_break(c) {
            ' '
        } else {
            c
        }
    };
    text.chars().map(safe).collect()
}

fn cut(text: &str, width: usize) -> String {
    if Span::raw(text).width() <= width {
        return text.into();
    }
    let mut out = String::new();
    let mut used = 1;
    for c in text.chars() {
        used += Span::raw(c.to_string()).width();
        if used > width {
            break;
        }
        out.push(c);
    }
    out = out.trim_end().into();
    if width > 0 {
        out.push('…');
    }
    out
}

fn cell(text: &str, width: usize, style: Style) -> Span<'static> {
    let mut text = cut(&clean(text), width);
    let used = Span::raw(text.as_str()).width();
    text.push_str(&" ".repeat(width.saturating_sub(used)));
    Span::styled(text, style)
}

/// A column of `width` with its `gap`, or nothing when it has no width.
fn fit(text: &str, width: usize, gap: usize, style: Style) -> Span<'static> {
    let mut column = cell(text, width.saturating_sub(gap), style);
    column
        .content
        .to_mut()
        .push_str(&" ".repeat(gap.min(width)));
    column
}

fn lines(text: &str, width: usize, most: usize) -> Vec<String> {
    let text = clean(text);
    let mut lines = match most {
        1 => vec![text],
        _ => wrap(&text, width),
    };
    if lines.len() > most {
        let rest = lines.split_off(most - 1).join(" ");
        lines.push(rest);
    }
    lines.iter().map(|line| cut(line, width)).collect()
}

fn grid(columns: &[(&str, usize, usize)], gap: usize) -> Vec<Vec<Span<'static>>> {
    let columns = columns.iter().map(|(text, width, most)| {
        let lines = lines(text, width.saturating_sub(gap), *most);
        (lines, *width)
    });
    let columns: Vec<_> = columns.collect();
    let tall = columns.iter().map(|c| c.0.len()).max().unwrap_or(1);
    let line = |n: usize| {
        let of = |(lines, width): &(Vec<String>, usize)| {
            let text = lines.get(n).map_or("", String::as_str);
            fit(text, *width, gap, Style::new())
        };
        columns.iter().map(of).collect()
    };
    (0..tall).map(line).collect()
}

fn by_turns(mut free: usize, wants: &[[usize; 2]]) -> Vec<usize> {
    let mut given = vec![0; wants.len()];
    for want in [0, 1] {
        while free > 0
            && let Some(at) = (0..wants.len())
                .filter(|at| given[*at] < wants[*at][want])
                .min_by_key(|at| given[*at])
        {
            given[at] += 1;
            free -= 1;
        }
    }
    given
}

fn share(free: usize, first: usize, second: usize) -> usize {
    first.min((free * 3 / 5).max(free.saturating_sub(second)))
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let line = lines.last_mut().expect("never empty");
        let wide = Span::raw(line.as_str()).width() + 1 + Span::raw(word).width();
        if line.is_empty() {
            line.push_str(word);
        } else if wide <= width {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(word.into());
        }
        if Span::raw(lines[lines.len() - 1].as_str()).width() > width {
            let long = lines.pop().unwrap_or_default();
            lines.extend(hard_wrap(&long, width));
        }
    }
    lines
}

fn hard_wrap(text: &str, width: usize) -> Vec<String> {
    let (mut lines, mut used) = (vec![String::new()], 0);
    for c in text.chars() {
        let wide = Span::raw(c.to_string()).width();
        if used + wide > width.max(2) {
            let line = lines.last_mut().expect("never empty");
            let word = line
                .rfind(' ')
                .map_or(String::new(), |at| line.split_off(at + 1));
            used = Span::raw(word.as_str()).width();
            lines.push(word);
        }
        used += wide;
        lines.last_mut().expect("never empty").push(c);
    }
    lines
}
