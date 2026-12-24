//! The screen's state, and what each key and click does to it.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use serde_json::Value;

use super::data::{Job, Snapshot, str};
use super::theme::Theme;
use crate::machines::UNNAMED;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Inbox,
    Lanes,
    Queue,
}

pub const TABS: [Tab; 3] = [Tab::Inbox, Tab::Lanes, Tab::Queue];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Show(Tab),
    Next,
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
    Row(usize),
    Open,
    Back,
    Answer,
    Merge,
    Jump,
    Filter,
    Repo,
    Help,
    Quit,
    Confirm,
    Cancel,
    Suggest,
}

pub struct Key {
    pub act: Act,
    pub keys: &'static [KeyCode],
    pub shown: &'static str,
    pub short: &'static str,
    pub long: &'static str,
}

const fn key(
    act: Act,
    keys: &'static [KeyCode],
    shown: &'static str,
    short: &'static str,
    long: &'static str,
) -> Key {
    Key {
        act,
        keys,
        shown,
        short,
        long,
    }
}

use KeyCode::Char;

pub const KEYS: &[Key] = &[
    key(
        Act::Open,
        &[KeyCode::Enter],
        "↵",
        "open",
        "open the lane's page",
    ),
    key(
        Act::Back,
        &[KeyCode::Esc, KeyCode::Backspace],
        "esc",
        "back",
        "go back, or clear the filter",
    ),
    key(
        Act::Answer,
        &[Char('a')],
        "a",
        "answer",
        "answer the lane's question",
    ),
    key(
        Act::Merge,
        &[Char('m')],
        "m",
        "merge",
        "merge the lane's PR (asks first)",
    ),
    key(
        Act::Jump,
        &[Char('g')],
        "g",
        "terminal",
        "go to the lane's terminal in Herdr",
    ),
    key(
        Act::Filter,
        &[Char('/')],
        "/",
        "filter",
        "show only rows with this text",
    ),
    key(
        Act::Repo,
        &[Char('r')],
        "r",
        "repo",
        "show one repo, then the next",
    ),
    key(
        Act::Next,
        &[KeyCode::Tab, KeyCode::BackTab],
        "tab",
        "switch",
        "switch between Inbox, Lanes and Queue",
    ),
    key(Act::Show(Tab::Inbox), &[Char('1')], "1", "", "Inbox"),
    key(Act::Show(Tab::Lanes), &[Char('2')], "2", "", "Lanes"),
    key(Act::Show(Tab::Queue), &[Char('3')], "3", "", "Queue"),
    key(Act::Up, &[KeyCode::Up, Char('k')], "↑ k", "", "up"),
    key(Act::Down, &[KeyCode::Down, Char('j')], "↓ j", "", "down"),
    key(Act::PageUp, &[KeyCode::PageUp], "pgup", "", "a screen up"),
    key(
        Act::PageDown,
        &[KeyCode::PageDown, Char(' ')],
        "pgdn",
        "",
        "a screen down",
    ),
    key(Act::First, &[KeyCode::Home], "home", "", "to the top"),
    key(
        Act::Last,
        &[KeyCode::End, Char('G')],
        "end G",
        "",
        "to the end",
    ),
    key(Act::Help, &[Char('?')], "?", "keys", "this list"),
    key(Act::Quit, &[Char('q')], "q", "quit", "quit (ctrl-c too)"),
];

pub enum Dialog {
    Help,
    Answer {
        row: Value,
        text: Vec<char>,
        at: usize,
        suggestion: usize,
    },
    Merge {
        row: Value,
        lane: Value,
    },
}

#[derive(Default)]
pub struct App {
    pub data: Option<Snapshot>,
    pub stale: Option<(String, Instant)>,
    pub tab: Tab,
    selected: [usize; 3],
    pub top: [usize; 3],
    pub follow: bool,
    pub page: Option<i64>,
    pub page_top: usize,
    pub filter: String,
    pub typing: bool,
    pub repo: Option<String>,
    pub dialog: Option<Dialog>,
    pub dialog_top: usize,
    pub busy: bool,
    pub error: Option<String>,
    pub toast: Option<(Result<String, String>, Instant)>,
    pub theme: Theme,
    pub mouse: Position,
    pub hits: Vec<(Rect, Act)>,
    pub height: usize,
    pub frame: usize,
    pub quit: bool,
    pub machine: String,
    pub host: String,
}

/// A lane over all machines: each ledger counts its work ids from 1.
pub type LaneId<'a> = (&'a str, i64);

pub fn lane_id(row: &Value) -> Option<LaneId<'_>> {
    Some((str(row, "machine"), row["work_id"].as_i64()?))
}

fn identity(row: &Value) -> [Value; 5] {
    ["machine", "work_id", "id", "repo", "key"].map(|f| row[f].clone())
}

pub fn repo_name(row: &Value) -> &str {
    let repo = str(row, "repo");
    if repo.is_empty() { "no repo" } else { repo }
}

pub fn needs_owner(row: &Value) -> bool {
    row["group"] != "question" || (row["state"] == "open" && row["to"] != "orchestrator")
}

impl App {
    pub fn of(machine: &str) -> App {
        App {
            machine: machine.into(),
            ..App::default()
        }
    }

    fn all(&self, tab: Tab) -> &[Value] {
        self.data.as_ref().map_or(&[], |d| match tab {
            Tab::Inbox => &d.inbox,
            Tab::Lanes => &d.lanes,
            Tab::Queue => &d.queue,
        })
    }

    pub fn rows(&self, tab: Tab) -> Vec<&Value> {
        let filter = self.filter.to_lowercase();
        let fields = [
            "key",
            "repo",
            "title",
            "question",
            "why",
            "next_action",
            "step",
            "model",
            "account",
            "machine",
            "waiting",
        ];
        let has = |row: &&Value| {
            let repo = self.repo.as_deref().is_none_or(|r| repo_name(row) == r);
            let mut texts = fields.iter().map(|f| str(row, f));
            repo && texts.any(|t| t.to_lowercase().contains(&filter))
        };
        self.all(tab).iter().filter(has).collect()
    }

    pub fn count(&self, tab: Tab) -> usize {
        self.all(tab)
            .iter()
            .filter(|r| tab != Tab::Inbox || needs_owner(r))
            .count()
    }

    pub fn selected(&self) -> usize {
        self.selected[self.tab as usize]
    }

    /// The row's machine, this one by its host name until machines.toml names it.
    pub fn machine_of<'a>(&'a self, row: &'a Value) -> &'a str {
        match str(row, "machine") {
            UNNAMED => &self.host,
            name => name,
        }
    }

    pub fn here(&self, work: i64) -> LaneId<'_> {
        (&self.machine, work)
    }

    /// The lane whose page is open, else the selected one's.
    fn at(&self) -> Option<LaneId<'_>> {
        let row = || lane_id(self.rows(self.tab).get(self.selected())?);
        self.page.map(|work| self.here(work)).or_else(row)
    }

    /// [`App::at`] when it is this machine's: only its ledger has the page, the
    /// merge and the terminal.
    pub fn work(&self) -> Option<i64> {
        let (machine, work) = self.at()?;
        (machine == self.machine).then_some(work)
    }

    /// The inbox row `act` acts on: the selected one, else any of its lane's.
    fn item(&self, act: Act) -> Option<&Value> {
        let (group, state) = match act {
            Act::Merge => ("ready", "ready"),
            _ => ("question", "open"),
        };
        let listed = self.page.is_none() && self.tab == Tab::Inbox;
        let rows = || self.rows(Tab::Inbox).get(self.selected()).copied();
        let selected = listed.then(rows).flatten();
        let of_lane = self.at().into_iter().flat_map(|l| self.asks_of(l));
        let may = act != Act::Merge || self.work().is_some();
        (selected.into_iter().chain(of_lane))
            .find(|r| may && r["group"] == group && r["state"] == state)
    }

    pub fn asks_of<'a>(&'a self, lane: LaneId<'_>) -> impl Iterator<Item = &'a Value> {
        let rows = self.all(Tab::Inbox).iter();
        rows.filter(move |r| lane_id(r) == Some(lane))
    }

    pub fn waiting<'a>(&'a self, lane: LaneId<'_>) -> Option<&'a Value> {
        let owners = self.asks_of(lane).find(|r| needs_owner(r));
        owners.or_else(|| self.asks_of(lane).next())
    }

    pub fn lane(&self, lane: LaneId) -> Option<&Value> {
        let mut rows = self.all(Tab::Lanes).iter();
        rows.find(|r| lane_id(r) == Some(lane))
    }

    /// What is known of the other machines' rows on this tab, by name.
    pub fn read(&self) -> impl Iterator<Item = (&String, &Value)> {
        let read = self.data.as_ref().map(|d| &d.read[self.tab as usize]);
        read.and_then(Value::as_object).into_iter().flatten()
    }

    pub fn offers(&self, act: Act) -> bool {
        match act {
            Act::Open => self.page.is_none() && self.work().is_some(),
            Act::Back => self.page.is_some() || self.filtered(),
            Act::Answer | Act::Merge => self.item(act).is_some(),
            Act::Jump => self
                .work()
                .is_some_and(|w| self.lane(self.here(w)).is_some()),
            Act::Filter | Act::Repo => self.page.is_none(),
            _ => true,
        }
    }

    pub fn filtered(&self) -> bool {
        self.typing || !self.filter.is_empty() || self.repo.is_some()
    }

    pub fn moves(&self) -> bool {
        let working = |r: &&Value| r["agent"] == "working";
        let lanes = self.page.is_some() || self.tab == Tab::Lanes;
        self.busy || self.data.is_none() || (lanes && self.rows(Tab::Lanes).iter().any(working))
    }

    pub fn load(&mut self, data: Result<Snapshot, String>) {
        let data = match data {
            Ok(data) => data,
            Err(why) => {
                let since = self.stale.take().map_or_else(Instant::now, |s| s.1);
                self.stale = Some((why, since));
                return;
            }
        };
        let was = TABS.map(|t| {
            self.rows(t)
                .get(self.selected[t as usize])
                .map(|r| identity(r))
        });
        self.data = Some(data);
        self.stale = None;
        for (tab, was) in TABS.into_iter().zip(was) {
            let rows = self.rows(tab);
            let at = rows.iter().position(|r| Some(identity(r)) == was);
            let last = rows.len().saturating_sub(1);
            let selected = &mut self.selected[tab as usize];
            *selected = at.unwrap_or(*selected).min(last);
        }
    }

    pub fn done(&mut self, jump: bool, result: Result<String, String>) {
        if !jump {
            self.busy = false;
            if let Err(why) = result {
                (self.error, self.dialog_top) = (Some(why), usize::MAX);
                return;
            }
            self.dialog = None;
        }
        self.toast = Some((result, Instant::now()));
    }

    pub fn on(&mut self, event: Event) -> Option<Job> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Paste(text) => {
                for c in text.trim_end().chars() {
                    self.insert(if c.is_control() { ' ' } else { c });
                }
                None
            }
            Event::Mouse(mouse) => {
                self.mouse = Position::new(mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        let on = |(area, _): &&(Rect, Act)| area.contains(self.mouse);
                        let act = self.hits.iter().rev().find(on)?.1;
                        self.act(act)
                    }
                    MouseEventKind::ScrollUp => self.wheel(false),
                    MouseEventKind::ScrollDown => self.wheel(true),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn wheel(&mut self, down: bool) -> Option<Job> {
        let top = match (&self.dialog, self.page) {
            (Some(_), _) => &mut self.dialog_top,
            (None, Some(_)) => &mut self.page_top,
            (None, None) => &mut self.top[self.tab as usize],
        };
        *top = if down {
            top.saturating_add(3)
        } else {
            top.saturating_sub(3)
        };
        None
    }

    fn key(&mut self, key: KeyEvent) -> Option<Job> {
        if self.theme.takes(&key) {
            return None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == Char('c') {
            return self.act(Act::Quit);
        }
        match &self.dialog {
            Some(Dialog::Answer { .. }) => return self.edit(key, ctrl),
            Some(Dialog::Merge { .. }) => {
                return match key.code {
                    Char('y') => self.act(Act::Confirm),
                    Char('n' | 'q') | KeyCode::Esc => self.act(Act::Cancel),
                    KeyCode::Up | Char('k') => self.wheel(false),
                    KeyCode::Down | Char('j') => self.wheel(true),
                    _ => None,
                };
            }
            Some(Dialog::Help) => return self.act(Act::Cancel),
            None => {}
        }
        if self.typing {
            match key.code {
                Char(c) if !ctrl => self.insert(c),
                KeyCode::Backspace => drop(self.filter.pop()),
                KeyCode::Enter => self.typing = false,
                KeyCode::Esc | KeyCode::Up | KeyCode::Down => return self.press(key.code),
                _ => {}
            }
            return None;
        }
        if ctrl { None } else { self.press(key.code) }
    }

    fn press(&mut self, code: KeyCode) -> Option<Job> {
        let key = KEYS.iter().find(|k| k.keys.contains(&code))?;
        self.act(key.act)
    }

    fn insert(&mut self, c: char) {
        match &mut self.dialog {
            Some(Dialog::Answer { text, at, .. }) if !self.busy => {
                text.insert(*at, c);
                *at += 1;
            }
            None if self.typing => {
                self.filter.push(c);
                self.selected = [0; 3];
                self.follow = true;
            }
            _ => {}
        }
    }

    fn edit(&mut self, key: KeyEvent, ctrl: bool) -> Option<Job> {
        match key.code {
            KeyCode::Enter => return self.act(Act::Confirm),
            KeyCode::Esc => return self.act(Act::Cancel),
            KeyCode::Tab => return self.act(Act::Suggest),
            Char(c) if !ctrl => self.insert(c),
            _ => {}
        }
        let Some(Dialog::Answer { text, at, .. }) = &mut self.dialog else {
            return None;
        };
        if self.busy {
            return None;
        }
        match key.code {
            KeyCode::Backspace if *at > 0 => {
                *at -= 1;
                text.remove(*at);
            }
            KeyCode::Delete if *at < text.len() => drop(text.remove(*at)),
            KeyCode::Left => *at = at.saturating_sub(1),
            KeyCode::Right => *at = (*at + 1).min(text.len()),
            KeyCode::Home => *at = 0,
            KeyCode::End => *at = text.len(),
            Char('a') if ctrl => *at = 0,
            Char('e') if ctrl => *at = text.len(),
            Char('u') if ctrl => {
                text.drain(..*at);
                *at = 0;
            }
            Char('w') if ctrl => {
                let word = text[..*at].iter().rposition(|c| *c != ' ').unwrap_or(0);
                let from = text[..word]
                    .iter()
                    .rposition(|c| *c == ' ')
                    .map_or(0, |i| i + 1);
                text.drain(from..*at);
                *at = from;
            }
            _ => {}
        }
        None
    }

    fn act(&mut self, act: Act) -> Option<Job> {
        let last = self.rows(self.tab).len().saturating_sub(1);
        let screen = self.height.saturating_sub(2).max(1);
        match act {
            Act::Up => self.step(|at| at.saturating_sub(1), last),
            Act::Down => self.step(|at| at.saturating_add(1), last),
            Act::PageUp => self.step(|at| at.saturating_sub(screen), last),
            Act::PageDown => self.step(|at| at.saturating_add(screen), last),
            Act::First => self.step(|_| 0, last),
            Act::Last => self.step(|_| usize::MAX, last),
            Act::Row(at) if at == self.selected() => return self.act(Act::Open),
            Act::Row(at) => self.selected[self.tab as usize] = at.min(last),
            Act::Next => {
                let next = TABS[(self.tab as usize + 1) % TABS.len()];
                return self.act(Act::Show(next));
            }
            Act::Show(tab) => (self.tab, self.page) = (tab, None),
            Act::Open | Act::Merge | Act::Jump if self.at().is_some() && self.work().is_none() => {
                let machine = self.at()?.0;
                let why = format!("This lane is on {machine}: open Chaperone there");
                self.toast = Some((Err(why), Instant::now()));
            }
            Act::Open if self.page.is_none() => (self.page, self.page_top) = (self.work(), 0),
            Act::Open => {}
            Act::Back if self.page.is_some() => self.page = None,
            Act::Back => {
                self.filter.clear();
                (self.typing, self.repo) = (false, None);
            }
            Act::Filter => (self.typing, self.page) = (true, None),
            Act::Repo => self.next_repo(),
            Act::Help => (self.dialog, self.dialog_top) = (Some(Dialog::Help), 0),
            Act::Quit => self.quit = true,
            Act::Answer | Act::Merge if !self.offers(act) => {
                let none = if act == Act::Merge {
                    "This lane is not ready to merge"
                } else {
                    "This lane has no open question"
                };
                self.toast = Some((Err(none.into()), Instant::now()));
            }
            Act::Answer => {
                let row = self.item(act)?.clone();
                self.error = None;
                self.dialog = Some(Dialog::Answer {
                    row,
                    text: Vec::new(),
                    at: 0,
                    suggestion: 0,
                });
            }
            Act::Merge => {
                let row = self.item(act)?.clone();
                let lane = self.lane(lane_id(&row)?)?.clone();
                (self.error, self.dialog_top) = (None, 0);
                self.dialog = Some(Dialog::Merge { row, lane });
            }
            Act::Jump => {
                let lane = self.lane(self.at()?)?;
                let pane = lane["pane"].as_str().map(String::from);
                let workspace = str(lane, "workspace").to_string();
                self.toast = Some((Ok("Asking Herdr".into()), Instant::now()));
                return Some(Job::Jump { pane, workspace });
            }
            Act::Suggest => self.suggest(),
            Act::Cancel if self.busy => {}
            Act::Cancel => self.dialog = None,
            Act::Confirm if self.busy => {}
            Act::Confirm => {
                let job = match &self.dialog {
                    Some(Dialog::Answer { row, text, .. }) => {
                        let text = text.iter().collect::<String>().trim().to_string();
                        let id = row["id"].as_i64()?;
                        let machine = row["machine"].as_str().map(String::from);
                        (!text.is_empty()).then_some(Job::Answer { machine, id, text })
                    }
                    Some(Dialog::Merge { row, lane }) => Some(Job::Merge {
                        work: row["work_id"].as_i64()?,
                        head: str(&lane["handoff"]["handoff"], "commit").into(),
                    }),
                    _ => None,
                };
                (self.busy, self.error) = (job.is_some(), None);
                return job;
            }
        }
        None
    }

    fn step(&mut self, to: impl Fn(usize) -> usize, last: usize) {
        if self.page.is_some() {
            self.page_top = to(self.page_top);
        } else {
            let selected = &mut self.selected[self.tab as usize];
            *selected = to(*selected).min(last);
            self.follow = true;
        }
    }

    fn next_repo(&mut self) {
        let rows = TABS.map(|t| self.all(t));
        let mut repos: Vec<&str> = rows.into_iter().flatten().map(repo_name).collect();
        repos.sort_unstable();
        repos.dedup();
        let at = repos.iter().position(|r| Some(*r) == self.repo.as_deref());
        let next = repos.get(at.map_or(0, |i| i + 1)).map(|r| r.to_string());
        self.repo = next;
        self.selected = [0; 3];
        self.follow = true;
    }

    fn suggest(&mut self) {
        let Some(Dialog::Answer {
            row,
            text,
            at,
            suggestion,
        }) = &mut self.dialog
        else {
            return;
        };
        let options = row["options"].as_array().into_iter().flatten();
        let all = std::iter::once(&row["recommendation"]).chain(options);
        let all: Vec<&str> = all.filter_map(Value::as_str).collect();
        if let (Some(next), false) = (all.get(*suggestion % all.len().max(1)), self.busy) {
            *text = next.chars().collect();
            *at = text.len();
            *suggestion += 1;
        }
    }

    pub fn news(&mut self) -> Option<&Result<String, String>> {
        self.toast
            .take_if(|t| t.1.elapsed() > Duration::from_secs(8));
        self.toast.as_ref().map(|t| &t.0)
    }
}
