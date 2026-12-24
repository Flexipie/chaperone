//! Drawing. Every row, tab and key drawn is also where a click finds it.

use chaperone_core::work::LaneStory;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Position, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use serde_json::Value;

use super::app::{Act, App, Dialog, KEYS, Tab, lane_id, needs_owner, repo_name};
use super::data::{age, count, short, str};
use super::theme::{ACCENT, BAD, BOLD, DIM, GOOD, NEEDS, Theme, spinner};
use crate::inbox::span;

const WIDE: u16 = 120;
const PROSE: usize = 100;

struct Ui<'a> {
    buf: &'a mut Buffer,
    theme: &'a Theme,
    mouse: Position,
    hits: Vec<(Rect, Act)>,
    dialog_top: usize,
}

enum Entry {
    Head(String, usize),
    Gap,
    Row(usize),
    SecondLine(usize),
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let news = app.news().cloned();
    let mut ui = Ui {
        buf: frame.buffer_mut(),
        theme: &app.theme,
        mouse: app.mouse,
        hits: Vec::new(),
        dialog_top: app.dialog_top,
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
    if app.filtered() && app.page.is_none() {
        cursor = ui.filter(app, row(2));
        body.y += 1;
        body.height = body.height.saturating_sub(1);
    }
    let body = body.intersection(area);
    let last = area.height.saturating_sub(1);
    let (mut top, mut page_top) = (app.top, app.page_top);
    if app.data.is_none() {
        let text = match &app.stale {
            Some((why, _)) => format!("The ledger cannot be read: {why}"),
            None => format!("{} Reading the ledger", spinner(app.frame)),
        };
        ui.middle(body, &text);
    } else if let Some(work) = app.page {
        page_top = ui.page(app, work, body);
    } else {
        let at = app.tab as usize;
        top[at] = match app.tab {
            Tab::Inbox => ui.inbox(app, body),
            Tab::Lanes => ui.lanes(app, body),
            Tab::Queue => ui.queue(app, body),
        };
    }
    ui.rule(row(last.saturating_sub(1)));
    if let Some(news) = news {
        let (symbol, color, text) = match &news {
            Ok(text) => ("✓", GOOD, text),
            Err(text) => ("!", BAD, text),
        };
        let text = cut(&clean(text), area.width.saturating_sub(6).into());
        let spans = vec![format!(" {symbol} ").fg(color), Span::raw(text), " ".into()];
        ui.line(row(last.saturating_sub(1)), spans);
    }
    ui.keys(app, row(last));
    if let Some(dialog) = &app.dialog {
        ui.hits.clear();
        ui.buf.set_style(area, DIM);
        cursor = ui.dialog(app, dialog, area);
    }
    (app.dialog_top, app.hits) = (ui.dialog_top, ui.hits);
    (app.top, app.page_top) = (top, page_top);
    (app.follow, app.height) = (false, body.height.into());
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
        let y = area.y + area.height / 3;
        let line = Line::from(cut(&clean(text), area.width.into())).style(DIM);
        line.alignment(Alignment::Center).render(
            Rect {
                y,
                height: 1,
                ..area
            }
            .intersection(area),
            self.buf,
        );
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
        for (tab, name) in [
            (Tab::Inbox, "Inbox"),
            (Tab::Lanes, "Lanes"),
            (Tab::Queue, "Queue"),
        ] {
            let on = app.tab == tab;
            let n = app.count(tab);
            let waits = tab == Tab::Inbox && n > 0;
            let label = if on { BOLD.fg(ACCENT) } else { Style::new() };
            let number = if waits { BOLD.fg(NEEDS) } else { DIM };
            let place = Rect {
                x,
                width: area.right().saturating_sub(x),
                ..area
            };
            let spans = vec![
                Span::styled(format!(" {name} "), label),
                Span::styled(format!("{n} "), number),
            ];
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
                Span::raw(cut(&clean(&text), area.right().saturating_sub(x).into())).fg(BAD)
            }
            None => {
                let mut text = String::from("live");
                for (name, read) in app.read() {
                    text += &format!(", {name} {}", read_at(read));
                }
                let color = match app.read().any(|(_, r)| r["error"].is_string()) {
                    true => Style::new().fg(BAD),
                    false => DIM,
                };
                let room = area.right().saturating_sub(x + 1);
                Span::styled(cut(&clean(&text), room.into()) + " ", color)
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
        if app.filter.is_empty() && app.typing {
            spans.push(Span::styled("  type to filter", DIM));
        }
        if let Some(repo) = &app.repo {
            spans.push(Span::styled("   repo ", DIM));
            spans.push(Span::raw(repo.clone()));
        }
        spans.push(Span::styled(
            format!("   {shown} of {}", all.max(shown)),
            DIM,
        ));
        self.line(area, spans);
        app.typing
            .then(|| Position::new((area.x + end).min(area.right().saturating_sub(1)), area.y))
    }

    fn keys(&mut self, app: &App, area: Rect) {
        let mut x = area.x + 1;
        for key in KEYS
            .iter()
            .filter(|k| !k.short.is_empty() && app.offers(k.act))
        {
            let short = match key.act {
                Act::Back if app.page.is_none() => "clear",
                _ => key.short,
            };
            let spans = vec![
                Span::styled(key.shown, BOLD.fg(ACCENT)),
                Span::styled(format!(" {short}"), DIM),
            ];
            let width = Line::from(spans.clone()).width() as u16;
            if x + width > area.right() {
                break;
            }
            let place = Rect { x, width, ..area };
            self.line(place, spans);
            self.hit(place, key.act);
            x += width + 2;
        }
    }

    fn list(
        &mut self,
        app: &App,
        area: Rect,
        entries: &[Entry],
        row: impl Fn(usize, usize, bool) -> Vec<Span<'static>>,
    ) -> usize {
        let height = usize::from(area.height);
        let mut top = app.top[app.tab as usize].min(entries.len().saturating_sub(height));
        let at = entries
            .iter()
            .position(|e| matches!(e, Entry::Row(i) if *i == app.selected()));
        if let Some(at) = at.filter(|_| app.follow) {
            let from = if at > 0 && matches!(entries[at - 1], Entry::Head(..)) {
                at - 1
            } else {
                at
            };
            top = top.min(from).max((at + 1).saturating_sub(height));
        }
        let more = entries.len() > height;
        for ((n, entry), place) in entries.iter().enumerate().skip(top).zip(area.rows()) {
            let place = Rect {
                width: place.width.saturating_sub(more.into()),
                ..place
            };
            match entry {
                Entry::Gap => {}
                Entry::Head(name, n) => {
                    let name = Span::styled(format!(" {}", clean(name)), BOLD);
                    self.line(place, vec![name, Span::styled(format!("  {n}"), DIM)]);
                }
                Entry::Row(i) | Entry::SecondLine(i) => {
                    let on = *i == app.selected();
                    let second = matches!(entry, Entry::SecondLine(_));
                    let mut spans = vec![if on { "▌".fg(ACCENT) } else { " ".into() }];
                    spans.extend(row(*i, usize::from(place.width).saturating_sub(2), second));
                    self.line(place, spans);
                    if second {
                        continue;
                    }
                    let tall = matches!(entries.get(n + 1), Some(Entry::SecondLine(_)));
                    let both = Rect {
                        height: 1 + u16::from(tall),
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

    fn inbox(&mut self, app: &App, area: Rect) -> usize {
        let rows = app.rows(Tab::Inbox);
        if rows.is_empty() {
            let none = if app.filtered() {
                "No match in the inbox"
            } else {
                match app.read().all(|(_, r)| read_whole(r)) {
                    true => "Nothing needs you",
                    false => "Nothing needs you here, but not every machine was read",
                }
            };
            self.middle(area, none);
            return 0;
        }
        let mut entries = grouped(&rows, |r| group(r).to_string());
        let key = rows
            .iter()
            .map(|r| key_at(app, r).chars().count())
            .max()
            .unwrap_or(0)
            .min(22);
        let (mut list, mut detail) = (area, area);
        let mut lines;
        let mut room = usize::from(area.height);
        if area.width >= WIDE {
            list.width = area.width * 11 / 20;
            detail.x += list.width + 2;
            detail.width -= list.width + 3;
            lines = self.item(app, rows[app.selected()], detail.width.into());
            two_lines(
                &mut entries,
                &rows,
                app.selected(),
                usize::from(list.width).saturating_sub(key + 11),
                room,
            );
            for y in area.rows() {
                let bar = Span::styled("│", self.theme.border());
                self.line(
                    Rect {
                        x: list.right(),
                        width: 1,
                        ..y
                    },
                    vec![bar],
                );
            }
        } else {
            detail.x += 1;
            detail.width = detail.width.saturating_sub(2);
            lines = self.item(app, rows[app.selected()], detail.width.into());
            room -= (lines.len() + 1).min(room / 2);
            two_lines(
                &mut entries,
                &rows,
                app.selected(),
                usize::from(area.width).saturating_sub(key + 11),
                room,
            );
            let left = area.height.saturating_sub(entries.len() as u16);
            let most = left.clamp(area.height / 3, area.height / 2);
            let height = (lines.len() as u16 + 1).min(most);
            list.height -= height;
            self.rule(Rect {
                y: list.bottom(),
                height: height.min(1),
                ..area
            });
            detail.y = list.bottom() + 1;
            detail.height = height.saturating_sub(1);
            if lines.len() > detail.height.into() && detail.height > 0 {
                lines.truncate(usize::from(detail.height) - 1);
                lines.push(Line::styled("↵ shows the rest", DIM));
            }
        }
        self.text(detail, &lines, 0);

        self.list(app, list, &entries, |i, width, second| {
            let row = rows[i];
            let (symbol, color) = state(Some(row), None, app.frame);
            let quiet = if needs_owner(row) { Style::new() } else { DIM };
            let width_of_text = width.saturating_sub(key + 9);
            let tall = entries
                .iter()
                .any(|e| matches!(e, Entry::SecondLine(n) if *n == i));
            let text = clean(asks(row));
            let mut parts = wrap(&text, width_of_text).into_iter();
            let first = parts.next().unwrap_or_default();
            if second {
                let rest = parts.collect::<Vec<_>>().join(" ");
                let indent = Span::raw(" ".repeat(key + 4));
                return vec![indent, cell(&rest, width_of_text, quiet)];
            }
            let text = if tall { first } else { text };
            vec![
                Span::styled(format!("{symbol} "), color),
                cell(&key_at(app, row), key + 2, quiet),
                cell(&text, width_of_text, quiet),
                last(&since(app, row), 5),
            ]
        })
    }

    fn item(&self, app: &App, row: &Value, width: usize) -> Vec<Line<'static>> {
        let lane = lane_id(row).and_then(|l| app.lane(l));
        let brief = lane.map_or(&Value::Null, |l| &l["handoff"]["handoff"]["brief"]);
        let mut out = Prose::new(width);
        if row["group"] == "queue" {
            out.field("Repo", str(row, "repo"));
            out.field("Task", str(row, "key"));
        } else if app.page.is_none() {
            let title = lane.map_or(str(row, "title"), |l| str(l, "title"));
            out.field("Lane", &format!("{}  {title}", key(row)));
        }
        if let Some(secs) = row["age_secs"].as_u64() {
            let text = format!("{}, read {} ago", str(row, "machine"), span(secs));
            out.field("Machine", &text);
        }
        match str(row, "group") {
            "question" => {
                let label = if row["to"] == "orchestrator" {
                    "Asks orch."
                } else {
                    "Asks"
                };
                out.strong(label, str(row, "question"));
                out.field("Recommends", str(row, "recommendation"));
                for (i, option) in row["options"].as_array().into_iter().flatten().enumerate() {
                    let label = if i == 0 { "Options" } else { "" };
                    out.field(label, &format!("- {}", option.as_str().unwrap_or_default()));
                }
                out.field("Blocks", str(row, "blocks"));
                out.field("Link", str(row, "link"));
                out.field("Answer", str(&row["answer"], "text"));
            }
            "ready" => {
                out.field("PR", str(row, "pr"));
                out.field("Why safe", str(brief, "merge_case"));
                out.list("By hand", &brief["check_by_hand"]);
            }
            "queue" => out.strong(state_name(row), str(row, "why")),
            _ => {
                out.strong(state_name(row), str(row, "why"));
                let next = lane.map_or("", |l| str(l, "next_action"));
                out.field(
                    "Next",
                    if next.contains(str(row, "why")) {
                        ""
                    } else {
                        next
                    },
                );
            }
        }
        out.0
    }

    fn lanes(&mut self, app: &App, area: Rect) -> usize {
        let rows = app.rows(Tab::Lanes);
        if rows.is_empty() {
            let none = if app.filtered() {
                "No lane matches"
            } else {
                "No lane is running"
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
        let (model_w, account) = (widest(5, if gap == 2 { 18 } else { 10 }, &model), 8 + gap);
        let name_w = match area.width {
            160.. => 18,
            WIDE.. => 12,
            _ => 7,
        };
        let machine = widest(7, name_w, &|r| app.machine_of(r).to_string());
        let (step_w, age_w, tokens) = (8 + gap, 4 + gap, 6);
        let fixed = key + step_w + age_w + model_w + account + machine + tokens + 2;
        let free = (usize::from(area.width).saturating_sub(fixed + 3)).max(4);
        let waiting = |r: &Value| app.waiting(lane_id(r)?);
        let titles = widest(5, free.max(5), &|r| str(r, "title").to_string());
        let any_waits = rows.iter().any(|r| !waits_for(r, waiting(r)).is_empty());
        let title = if free > 60 && any_waits {
            titles.min(free * 3 / 5)
        } else {
            free
        };
        let next = free - title;
        let columns = |lane: [&str; 9], style: Style| {
            let mut spans = vec![
                cell(lane[0], key, style),
                cell(lane[1], title - gap.min(title), style),
                Span::raw(" ".repeat(gap)),
            ];
            if next > 0 {
                spans.push(cell(lane[2], next - gap, DIM));
                spans.push(Span::raw(" ".repeat(gap)));
            }
            let rest = [step_w, age_w, model_w, account, machine];
            spans.extend(rest.iter().zip(&lane[3..]).map(|(w, t)| cell(t, *w, style)));
            spans.push(last(lane[8], tokens));
            spans
        };
        let names = [
            "LANE",
            "TITLE",
            "WAITS FOR",
            "STEP",
            "LAST",
            "MODEL",
            "ACCOUNT",
            "MACHINE",
            "TOKENS",
        ];
        let mut head = vec![Span::raw("   ")];
        head.extend(columns(names, DIM));
        self.line(area.rows().next().unwrap_or(area), head);
        let list = Rect {
            y: area.y + 1,
            height: area.height.saturating_sub(1),
            ..area
        };
        let entries = grouped(&rows, |r| repo_name(r).to_string());
        self.list(app, list, &entries, |i, _, _| {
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
            let mut spans = vec![Span::styled(format!("{symbol} "), color)];
            spans.extend(columns(
                [
                    lane_key(row),
                    str(row, "title"),
                    waits_for(row, waiting),
                    &step(row),
                    &age(str(row, "last_activity_at")),
                    &or(&model(row)),
                    &or(str(row, "account")),
                    &cut(app.machine_of(row), machine - gap),
                    &row["tokens"].as_i64().map_or("-".into(), count),
                ],
                Style::new(),
            ));
            spans
        })
    }

    fn queue(&mut self, app: &App, area: Rect) -> usize {
        let rows = app.rows(Tab::Queue);
        if rows.is_empty() {
            let none = if app.filtered() {
                "Nothing in the queue matches"
            } else {
                "The queue is empty"
            };
            self.middle(area, none);
            return 0;
        }
        let entries = grouped(&rows, |r| match r["age_secs"].as_u64() {
            Some(secs) => format!("{}, read {} ago", str(r, "machine"), span(secs)),
            None => app.machine_of(r).to_string(),
        });
        let keys = rows.iter().map(|r| Span::raw(key(r)).width());
        let key_w = keys.max().unwrap_or(0).min(24) + 2;
        self.list(app, area, &entries, |i, width, _| {
            let row = rows[i];
            let (symbol, color) = match row["error"].is_string() {
                true => ("!", BOLD.fg(BAD)),
                false => ("○", DIM),
            };
            let (waiting, style) = match row["waiting"].as_str() {
                Some(why) => (why, DIM),
                None => ("may start", Style::new()),
            };
            vec![
                Span::styled(format!("{symbol} "), color),
                cell(&key(row), key_w, Style::new()),
                cell(waiting, width.saturating_sub(key_w + 7), style),
                last(&age(str(row, "added_at")), 5),
            ]
        })
    }

    fn page(&mut self, app: &App, work: i64, area: Rect) -> usize {
        let story = app
            .data
            .as_ref()
            .and_then(|d| d.page.as_ref())
            .filter(|p| p.0 == work);
        let Some((_, story)) = story else {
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
        let (waiting, lane) = (app.waiting(app.here(work)), app.lane(app.here(work)));
        let (symbol, color) = state(waiting, lane, app.frame);
        let w = &story.item;
        let key = w
            .source_id
            .clone()
            .unwrap_or_else(|| format!("work {work}"));
        let width = usize::from(area.width).saturating_sub(4);
        let title = cut(&clean(&format!("{key}  {}", w.title)), width);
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
        let width = usize::from(body.width).saturating_sub(1).min(PROSE);
        let mut out = Prose::new(width);
        if side.is_none() {
            facts(&mut out, story, lane);
        }
        if waiting.is_some() {
            out.head("Waits for you");
        }
        for (i, row) in app.asks_of(app.here(work)).enumerate() {
            if i > 0 {
                out.gap();
            }
            out.0.extend(self.item(app, row, width));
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
            let more = Span::styled("↓", DIM);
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
            facts(&mut out, story, lane);
            checks(&mut out, story);
            self.text(side, &out.0, 0);
        }
        top
    }

    fn dialog(&mut self, app: &App, dialog: &Dialog, area: Rect) -> Option<Position> {
        let width = area.width.saturating_sub(4).min(78);
        let inner = usize::from(width).saturating_sub(4);
        let mut out = Prose::new(inner);
        let mut field = None;
        let (title, buttons): (String, &[(Act, &str, &str)]) =
            match dialog {
                Dialog::Help => {
                    let working = spinner(app.frame);
                    let mut symbols = [
                        ("?", NEEDS, "asks you a question"),
                        ("✓", GOOD, "ready to merge"),
                        ("!", BAD, "blocked or stopped"),
                        (working, ACCENT, "its agent is working"),
                        ("○", Color::Reset, "idle, or not known"),
                    ]
                    .into_iter();
                    for key in KEYS {
                        let mut line = vec![
                            Span::styled(format!("{:<8}", key.shown), BOLD.fg(ACCENT)),
                            cell(key.long, 38, Style::new()),
                        ];
                        if let Some((symbol, color, text)) = symbols.next() {
                            line.extend([format!("{symbol}  ").fg(color), text.into()]);
                        }
                        out.0.push(Line::from(line));
                    }
                    ("Keys".into(), &[(Act::Cancel, "esc", "close")])
                }
                Dialog::Answer { row, text, at, .. } => {
                    let lines = self.item(app, row, inner);
                    out.0.extend(lines);
                    out.gap();
                    field = Some((out.0.len(), *at));
                    let mut line = String::new();
                    for c in text {
                        line.push(*c);
                    }
                    out.0
                        .extend(hard_wrap(&line, inner - 2).into_iter().enumerate().map(
                            |(i, l)| {
                                let mark = if i == 0 { "❯ " } else { "  " };
                                Line::from(vec![mark.fg(ACCENT), l.into()])
                            },
                        ));
                    (
                        format!("Answer {}", key(row)),
                        &[
                            (Act::Confirm, "↵", "send"),
                            (Act::Suggest, "tab", "fill in a suggestion"),
                            (Act::Cancel, "esc", "cancel"),
                        ],
                    )
                }
                Dialog::Merge { row, lane } => {
                    let handoff = &lane["handoff"]["handoff"];
                    out.strong(
                        "",
                        "This squash-merges the PR on GitHub. It cannot be undone.",
                    );
                    out.field("Commit", short(str(handoff, "commit")));
                    out.0.extend(self.item(app, row, inner));
                    (
                        format!("Merge {}?", str(row, "pr")),
                        &[(Act::Confirm, "y", "merge"), (Act::Cancel, "esc", "cancel")],
                    )
                }
            };
        if let Some(why) = &app.error {
            out.gap();
            let lines = wrap(&clean(why), inner - 2).into_iter().enumerate();
            out.0.extend(lines.map(|(i, l)| {
                Line::from(format!("{} {l}", if i == 0 { "!" } else { " " })).fg(BAD)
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
            let more = Span::styled("↓ more", DIM);
            self.line(
                Rect::new(body.x, y, body.width, 1).intersection(body),
                vec![more],
            );
        }
        let foot = Rect {
            y: body.bottom().saturating_sub(1),
            height: body.height.min(1),
            ..body
        };
        if app.busy {
            let busy = format!("{} Working", spinner(app.frame)).fg(ACCENT);
            self.line(foot, vec![busy]);
            return None;
        }
        let mut x = foot.x;
        for (act, shown, short) in buttons {
            let spans = vec![
                Span::styled(*shown, BOLD.fg(ACCENT)),
                Span::styled(format!(" {short}"), DIM),
            ];
            let place = Rect {
                x,
                width: foot.right().saturating_sub(x),
                ..foot
            };
            let width = self.line(place, spans);
            self.hit(Rect { width, ..place }, *act);
            x += width + 3;
        }
        let (line, at) = field?;
        let Some(Dialog::Answer { text: typed, .. }) = &app.dialog else {
            return None;
        };
        let before: String = typed[..at].iter().collect();
        let lines = hard_wrap(&before, inner - 2);
        let (x, y) = (
            Span::raw(lines.last()?.clone()).width() as u16 + 2,
            lines.len() - 1,
        );
        let y = text.y + (line + y).checked_sub(top)? as u16;
        (y < text.bottom()).then(|| Position::new(text.x + x, y))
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

    fn head(&mut self, name: &'static str) {
        self.gap();
        self.0.push(Line::from(Span::styled(name, BOLD.fg(ACCENT))));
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
            let label = Span::styled(format!("{label:<LABEL$}"), DIM);
            self.0
                .push(Line::from(vec![label, Span::styled(line, style)]));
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

fn facts(out: &mut Prose, s: &LaneStory, lane: Option<&Value>) {
    let w = &s.item;
    let or = |v: &Option<String>| v.clone().unwrap_or_default();
    let round = s
        .progress
        .review_round
        .map_or(String::new(), |n| format!(", round {n}"));
    let last = age(&s.progress.last_activity_at);
    out.field(
        "Step",
        &format!("{}{round}, last active {last}", s.progress.step),
    );
    out.field("Repo", &or(&w.repo_slug));
    out.field("PR", &or(&w.pr_ref));
    if let Some(at) = &s.page.merged_at {
        out.field("Merged", &format!("{} ago", age(at)));
    }
    if !s.ready {
        out.field("Not ready", &or(&s.ready_reason));
    }
    out.field("Next", &or(&w.next_action));
    out.field("Model", &lane.map_or(String::new(), model));
    out.field("Account", &or(&w.account));
    out.field("Branch", &or(&w.branch));
    let total = &s.tokens["total"];
    let n = |k: &str| total[k].as_i64().map_or("?".into(), count);
    if total.is_object() {
        let (fresh, write, read) = (n("uncached_input"), n("cache_write"), n("cache_read"));
        out.field(
            "Tokens",
            &format!("{fresh} fresh, {write} cache write, {} output", n("output")),
        );
        out.field("", &format!("{read} read from cache"));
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
            out.point(" ".into(), &format!("↳ {answer}"), DIM);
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
            DIM,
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
    let agent = lane.map_or("", |l| str(l, "agent"));
    match waiting.map(|r| (str(r, "group"), needs_owner(r))) {
        Some(("question", true)) => ("?", BOLD.fg(NEEDS)),
        Some(("ready", _)) => ("✓", BOLD.fg(GOOD)),
        Some(("blocked" | "queue", _)) => ("!", BOLD.fg(BAD)),
        _ if agent == "working" => (spinner(frame), Style::new().fg(ACCENT)),
        Some(_) => ("?", DIM),
        None => ("○", DIM),
    }
}

fn state_name(row: &Value) -> &'static str {
    match str(row, "state") {
        "blocked" => "Blocked",
        "stopped" => "Stopped",
        "not starting" => "Not started",
        "restarting" => "Restarting",
        _ => "Needs you",
    }
}

fn group(row: &Value) -> &'static str {
    match (str(row, "group"), str(row, "state")) {
        ("question", "open") if row["to"] == "orchestrator" => "With the orchestrator",
        ("question", "open") => "Questions",
        ("question", _) => "Answered, not yet read",
        ("ready", _) => "Ready to merge",
        ("queue", "restarting") => "Orchestrator restarting",
        ("queue", _) => "Queue stopped",
        _ => "Stuck",
    }
}

/// Gives each inbox row whose text is wider than `width` a second line when
/// all of them fit in `room` lines, else the selected one when it does.
fn two_lines(
    entries: &mut Vec<Entry>,
    rows: &[&Value],
    selected: usize,
    width: usize,
    room: usize,
) {
    let long = |i: usize| Span::raw(clean(asks(rows[i]))).width() > width;
    let all = (0..rows.len()).filter(|i| long(*i)).count();
    let all_fit = entries.len() + all <= room;
    let one_fits = entries.len() < room;
    for at in (0..entries.len()).rev() {
        if let Entry::Row(i) = entries[at]
            && long(i)
            && (all_fit || (one_fits && i == selected))
        {
            entries.insert(at + 1, Entry::SecondLine(i));
        }
    }
}

fn asks(row: &Value) -> &str {
    match str(row, "group") {
        "question" => str(row, "question"),
        "ready" => str(row, "title"),
        _ => str(row, "why"),
    }
}

/// What the lane asks of the owner or waits for, empty when it just works:
/// any other `next_action` can be older than the lane's step.
fn waits_for<'a>(row: &'a Value, waiting: Option<&'a Value>) -> &'a str {
    if let Some(waiting) = waiting.filter(|w| w["group"] == "blocked" || w["state"] == "open") {
        return asks(waiting);
    }
    let next = str(row, "next_action");
    let lower = next.to_lowercase();
    let waits = ["needs you", "wait", "blocked", "parked"];
    if waits.iter().any(|w| lower.starts_with(w)) {
        next
    } else {
        ""
    }
}

fn grouped(rows: &[&Value], name: impl Fn(&Value) -> String) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut at = 0;
    for same in rows.chunk_by(|a, b| name(a) == name(b)) {
        if at > 0 {
            entries.push(Entry::Gap);
        }
        entries.push(Entry::Head(name(same[0]), same.len()));
        entries.extend((at..at + same.len()).map(Entry::Row));
        at += same.len();
    }
    entries
}

/// `chaperone#490` for `Flexipie/chaperone#490`, a tracker key as it is.
fn key_of(row: &Value) -> String {
    let key = match (str(row, "key"), str(row, "repo")) {
        ("", "") if row["group"] == "queue" => "queue",
        ("", repo) if row["group"] == "queue" => repo,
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
    age(row["asked_at"].as_str().or_else(lane).unwrap_or_default())
}

fn step(row: &Value) -> String {
    match (str(row, "step"), row["review_round"].as_i64()) {
        ("in review", Some(n)) => format!("review {n}"),
        ("in review", None) => "review".into(),
        (step, _) => step.into(),
    }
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

fn last(text: &str, width: usize) -> Span<'static> {
    Span::styled(format!("{text:>width$}"), DIM)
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
            lines.push(String::new());
            used = 0;
        }
        used += wide;
        lines.last_mut().expect("never empty").push(c);
    }
    lines
}
