//! The screen's state, and what each key and click does to it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chaperone_core::questions::starts_with;
use chaperone_core::queue::Level;
use chaperone_core::work::{LaneStory, Point, pr_ref_ok};
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use serde_json::{Value, json};

use super::data::{Job, NONE_OPEN, Read, Snapshot, now, says, str, works};
use super::theme::Theme;
use crate::inbox::{CLOSED, decide};
use crate::issues;
use crate::lanes::MERGING;
use crate::machines::{Machines, UNNAMED};
use crate::suites;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Home,
    Inbox,
    Lanes,
    Queue,
    Usage,
    Merges,
    Bots,
}

pub const TABS: [Tab; 7] = [
    Tab::Home,
    Tab::Inbox,
    Tab::Lanes,
    Tab::Queue,
    Tab::Usage,
    Tab::Merges,
    Tab::Bots,
];
const REREAD_PLANS: Duration = Duration::from_secs(300);
const REREAD_STATES: Duration = Duration::from_secs(30);
const REREAD_ISSUES: Duration = Duration::from_secs(60);
const REREAD_MERGE_QUEUES: Duration = Duration::from_secs(60);
const REREAD_KEPT_PLANS: Duration = Duration::from_secs(60);
const REREAD_BOTS: Duration = Duration::from_secs(60);
/// The second click of a double click is not for the dialog the first one opened.
const NO_CLICKS: Duration = Duration::from_secs(1);
const REREAD_DAILY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Show(Tab),
    Next,
    Previous,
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
    Overrule,
    Merge,
    Approve,
    Jump,
    New,
    Earlier,
    Later,
    Remove,
    FullSend,
    Pause,
    Limits,
    Level,
    Filter,
    Repo,
    Help,
    Quit,
    Confirm,
    Cancel,
    Suggest,
    Pick(usize),
    Mark,
    Write,
    Fewer,
    More,
    Run,
    Yes,
    No,
    PutOff,
}

impl Act {
    pub fn is_of_row(self) -> bool {
        use Act::{Answer, Earlier, FullSend, Jump, Later, Merge, Open, Overrule, Remove, Run};
        matches!(
            self,
            Open | Answer | Overrule | Merge | Jump | Earlier | Later | Remove | FullSend | Run
        ) || self.is_of_item()
    }

    /// Of the item Home shows, whichever row is selected.
    pub fn is_of_item(self) -> bool {
        matches!(self, Act::Yes | Act::No | Act::PutOff)
    }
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
        "back, or clear the filter",
    ),
    key(
        Act::Answer,
        &[Char('a')],
        "a",
        "answer",
        "answer the lane's question",
    ),
    key(
        Act::Overrule,
        &[Char('o')],
        "o",
        "overrule",
        "overrule what was chosen for you",
    ),
    key(
        Act::Merge,
        &[Char('m')],
        "m",
        "merge",
        "merge the PR (↵ confirms)",
    ),
    key(
        Act::Jump,
        &[Char('g')],
        "g",
        "open terminal",
        "go to its Herdr terminal",
    ),
    key(Act::Yes, &[Char('y')], "y", "", "yes to it (↵ confirms)"),
    key(
        Act::No,
        &[Char('n')],
        "n",
        "",
        "no (elsewhere: send issues)",
    ),
    key(
        Act::PutOff,
        &[Char('l')],
        "l",
        "",
        "later: the next item first",
    ),
    key(
        Act::New,
        &[Char('n')],
        "n",
        "new",
        "send issues to the queue",
    ),
    key(
        Act::Earlier,
        &[Char('K')],
        "K",
        "earlier",
        "start this item earlier",
    ),
    key(
        Act::Later,
        &[Char('J')],
        "J",
        "later",
        "start this item later",
    ),
    key(
        Act::Remove,
        &[Char('x')],
        "x",
        "remove",
        "take it out (asks first)",
    ),
    key(
        Act::FullSend,
        &[Char('f')],
        "f",
        "full send",
        "full send on (asks) or off",
    ),
    key(
        Act::Run,
        &[Char('R')],
        "R",
        "run",
        "queue a run of the bot (asks)",
    ),
    key(
        Act::Pause,
        &[Char('p')],
        "p",
        "pause",
        "pause or resume the queue",
    ),
    key(
        Act::Limits,
        &[Char('l')],
        "l",
        "limits",
        "change the lanes at once",
    ),
    key(
        Act::Level,
        &[Char('s')],
        "s",
        "level",
        "what a repo does by itself",
    ),
    key(
        Act::Filter,
        &[Char('/')],
        "/",
        "filter",
        "only rows with this text",
    ),
    key(
        Act::Repo,
        &[Char('r')],
        "r",
        "repo",
        "one repo, then the next",
    ),
    key(
        Act::Next,
        &[KeyCode::Tab],
        "tab",
        "switch",
        "next view (back: ⇧tab)",
    ),
    key(Act::Previous, &[KeyCode::BackTab], "", "", ""),
    key(
        Act::Show(Tab::Home),
        &[Char('0')],
        "0",
        "",
        "Home: the day at a glance",
    ),
    key(
        Act::Show(Tab::Inbox),
        &[Char('1')],
        "1-5",
        "",
        "Inbox Lanes Queue Usage Merges",
    ),
    key(Act::Show(Tab::Lanes), &[Char('2')], "2", "", ""),
    key(Act::Show(Tab::Queue), &[Char('3')], "3", "", ""),
    key(Act::Show(Tab::Usage), &[Char('4')], "4", "", ""),
    key(Act::Show(Tab::Merges), &[Char('5')], "5", "", ""),
    key(
        Act::Show(Tab::Bots),
        &[Char('6')],
        "6",
        "",
        "Bots: p there pauses one",
    ),
    key(
        Act::Up,
        &[KeyCode::Up, Char('k')],
        "↑↓ k j",
        "",
        "up and down",
    ),
    key(Act::Down, &[KeyCode::Down, Char('j')], "↓ j", "", ""),
    key(
        Act::PageUp,
        &[KeyCode::PageUp],
        "pgup dn",
        "",
        "a screen up, or down",
    ),
    key(
        Act::PageDown,
        &[KeyCode::PageDown, Char(' ')],
        "pgdn",
        "",
        "",
    ),
    key(
        Act::First,
        &[KeyCode::Home],
        "home end",
        "",
        "to the top, or the end",
    ),
    key(Act::Last, &[KeyCode::End, Char('G')], "end G", "", ""),
    key(Act::Help, &[Char('?')], "?", "all", "all the keys"),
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
    New(New),
    Remove {
        machine: Option<String>,
        key: String,
    },
    FullSend {
        row: Value,
    },
    Limits {
        rows: Vec<Limit>,
        selected: usize,
        levels: bool,
    },
    Bot {
        act: &'static str,
        machine: Option<String>,
        id: String,
        repo: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Repo,
    Issues,
    Label,
    Write,
}

/// Sending work: a repo, then its issues and a label, or a line of text.
#[derive(Default)]
pub struct New {
    pub step: Step,
    pub repo: String,
    pub machine: String,
    pub text: Vec<char>,
    pub at: usize,
    pub selected: usize,
    pub marked: Vec<String>,
}

impl New {
    fn go(&mut self, step: Step) {
        (self.step, self.at, self.selected) = (step, 0, 0);
        self.text.clear();
    }

    pub fn typed(&self) -> String {
        self.text.iter().collect::<String>().trim().to_string()
    }
}

pub struct Limit {
    pub machine: String,
    /// None is the whole machine.
    pub repo: Option<String>,
    pub was: Option<u32>,
    pub now: Option<u32>,
}

/// A row of the issue picker.
pub struct Issue {
    pub key: String,
    pub title: String,
    /// Its labels on GitHub, its state in Linear.
    pub about: String,
    /// Why it cannot be sent: it is in the queue, or a lane has it.
    pub taken: Option<&'static str>,
}

#[derive(Default)]
pub struct Page {
    pub story: Option<(Box<LaneStory>, Instant)>,
    pub error: Option<String>,
    asked: Option<Instant>,
}

#[derive(Default)]
pub struct App {
    pub data: Option<Snapshot>,
    pub stale: Option<(String, Instant)>,
    pub tab: Tab,
    selected: [usize; TABS.len()],
    pub top: [usize; TABS.len()],
    pub scrolled: [bool; TABS.len()],
    pub page: Option<(String, i64)>,
    pub page_top: usize,
    pub pages: HashMap<(String, i64), Page>,
    pub visit: Option<(String, Command)>,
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
    pub replaced: bool,
    pub machine: String,
    pub host: String,
    pub machines: Arc<Machines>,
    /// What `queue next` said last on each other machine, and the `error` of
    /// a later read that failed.
    others: HashMap<String, Value>,
    others_read: HashMap<String, Instant>,
    /// The jobs not done yet, in order: the machine one pauses (true) or resumes.
    pub writing: VecDeque<Option<(String, bool)>>,
    pub github: Option<Vec<Vec<Point>>>,
    pub repos: Option<Result<Vec<Value>, String>>,
    pub issues: HashMap<String, Value>,
    pub issues_read: HashMap<String, Instant>,
    /// The last accounts read, and why a later read failed.
    pub plans: Option<Vec<Value>>,
    pub plans_error: Option<String>,
    plans_read: Option<Instant>,
    kept_plans_read: Option<Instant>,
    /// The PRs in the merge queues, by repo and position, and by repo when and how it was read.
    pub merges: Vec<Value>,
    pub merge_queues: Value,
    pub merge_queues_error: Option<String>,
    merge_queues_read: Option<Instant>,
    pub bots: Vec<Value>,
    /// Home's line of the bots, None until they are read.
    pub bots_line: Option<Value>,
    bots_known: bool,
    /// The actions on a bot that are done.
    pub bots_acts: usize,
    bots_read: Option<Instant>,
    /// The machine and id of the bot whose page is open.
    pub bot: Option<(String, String, String)>,
    /// What `stats --daily` said last, of an earlier start until it is read; null when never.
    pub daily: Value,
    pub daily_error: Option<String>,
    daily_read: Option<Instant>,
    /// When the open dialog opened.
    pub opened: Option<Instant>,
    /// The item that needs the owner as Home drew it.
    pub drawn: Option<Item>,
    /// The items put off, in that order.
    later: Vec<Item>,
    asked: HashSet<Read>,
}

/// A lane over all machines: each ledger counts its work ids from 1.
pub type LaneId<'a> = (&'a str, i64);

pub fn lane_id(row: &Value) -> Option<LaneId<'_>> {
    Some((str(row, "machine"), row["work_id"].as_i64()?))
}

type Identity = ([Value; 9], bool);

/// A row and its state: one that turns from stuck to ready asks something else.
pub type Item = (Identity, Value);

pub fn item(row: &Value) -> Item {
    (identity(row), row["state"].clone())
}

/// Its machine, its id and its repo, "" with none.
fn bot_key(bot: &Value) -> (String, String, String) {
    let of = |k| str(bot, k).to_string();
    (of("machine"), of("id"), of("repo"))
}

fn identity(row: &Value) -> Identity {
    let fields = [
        "machine",
        "work_id",
        "id",
        "repo",
        "key",
        "tool",
        "name",
        "number",
        "close_with",
    ];
    (fields.map(|f| row[f].clone()), row["group"] == "repo")
}

pub fn repo_name(row: &Value) -> &str {
    let repo = str(row, "repo");
    if repo.is_empty() { "no repo" } else { repo }
}

fn not_read(machine: &str) -> String {
    format!("The queue of {machine} was not read yet")
}

/// Whether `text` is a whole `owner/name`.
fn is_repo(text: &str) -> bool {
    let ok = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    let part = |p: &str| !p.is_empty() && p.chars().all(ok);
    text.split_once('/')
        .is_some_and(|(owner, name)| part(owner) && part(name))
}

pub fn needs_owner(row: &Value) -> bool {
    match str(row, "group") {
        "question" => row["state"] == "open" && row["to"] != "orchestrator",
        "ready" => row["state"] != MERGING && row["state"] != suites::WAITS,
        "queue" => row["state"] != "not read",
        group => !["repo", "choice", "merged"].contains(&group),
    }
}

impl App {
    pub fn of(machine: &str) -> App {
        App {
            machine: machine.into(),
            ..App::default()
        }
    }

    pub fn all(&self, tab: Tab) -> &[Value] {
        if tab == Tab::Merges {
            return &self.merges;
        }
        if tab == Tab::Bots {
            return &self.bots;
        }
        self.data.as_ref().map_or(&[], |d| match tab {
            Tab::Inbox => &d.inbox,
            Tab::Lanes => &d.lanes,
            Tab::Queue => &d.queue,
            Tab::Home | Tab::Usage | Tab::Merges | Tab::Bots => &[],
        })
    }

    pub fn rows(&self, tab: Tab) -> Vec<&Value> {
        match tab {
            Tab::Home => self.placed(tab).into_iter().map(|(_, row)| row).collect(),
            Tab::Bots => self.bots.iter().collect(),
            _ => self.matching(self.all(tab)),
        }
    }

    /// What needs the owner, the item Home shows first: the one it drew last while that waits.
    pub fn needs(&self) -> Vec<&Value> {
        let mut rows = self.rows(Tab::Inbox);
        rows.retain(|r| needs_owner(r));
        rows.sort_by_cached_key(|row| {
            let item = item(row);
            match self.later.iter().position(|l| *l == item) {
                _ if self.drawn.as_ref() == Some(&item) => 0,
                None => 1,
                Some(at) => 2 + at,
            }
        });
        rows
    }

    fn drew_the_item(&self) -> bool {
        self.drawn == self.needs().first().map(|row| item(row))
    }

    /// The lanes at work and what needs the owner, over all repos.
    pub fn counts(&self) -> Option<[usize; 2]> {
        let lanes = &self.data.as_ref()?.lanes;
        let working = lanes.iter().filter(|l| works(l)).count();
        Some([working, self.count(Tab::Inbox)])
    }

    /// Each row with the page it is of. Home has one item and the lanes, a null row where it has
    /// none, so that either can be selected.
    fn placed(&self, tab: Tab) -> Vec<(Tab, &Value)> {
        if tab != Tab::Home {
            return self.rows(tab).into_iter().map(|row| (tab, row)).collect();
        }
        let item = self.needs().first().copied().unwrap_or(&Value::Null);
        let mut lanes = self.rows(Tab::Lanes);
        if lanes.is_empty() {
            lanes.push(&Value::Null);
        }
        let lanes = lanes.into_iter().map(|row| (Tab::Lanes, row));
        [(Tab::Inbox, item)].into_iter().chain(lanes).collect()
    }

    pub fn selected_row(&self) -> Option<(Tab, &Value)> {
        self.placed(self.tab).get(self.selected()).copied()
    }

    fn held(&self) -> [Option<(Tab, usize, Identity)>; TABS.len()] {
        TABS.map(|tab| {
            let (rows, at) = (self.placed(tab), self.selected[tab as usize]);
            let (pane, row) = *rows.get(at)?;
            let first = rows.iter().position(|r| r.0 == pane)?;
            Some((pane, at - first, identity(row)))
        })
    }

    fn hold(&mut self, was: [Option<(Tab, usize, Identity)>; TABS.len()]) {
        for (tab, was) in TABS.into_iter().zip(was) {
            let rows = self.placed(tab);
            let at = was.and_then(|(pane, place, row)| {
                let first = rows.iter().position(|r| r.0 == pane)?;
                let end = rows.iter().rposition(|r| r.0 == pane)?;
                let same = |r: &(Tab, &Value)| r.0 == pane && identity(r.1) == row;
                let same = rows.iter().position(same);
                Some(same.unwrap_or((first + place).min(end)))
            });
            let last = rows.len().saturating_sub(1);
            let selected = &mut self.selected[tab as usize];
            *selected = at.unwrap_or(*selected).min(last);
        }
    }

    fn matching<'a>(&self, rows: &'a [Value]) -> Vec<&'a Value> {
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
            "label",
            "waiting",
            "says",
            "choice",
            "author",
        ];
        let has = |row: &&Value| {
            let repo = self.repo.as_deref().is_none_or(|r| repo_name(row) == r);
            let mut texts = fields.iter().map(|f| str(row, f));
            let titled = || self.title(str(row, "key")).to_lowercase();
            repo && (filter.is_empty()
                || texts.any(|t| t.to_lowercase().contains(&filter))
                || titled().contains(&filter))
        };
        rows.iter().filter(has).collect()
    }

    pub fn has_merge_queue(&self) -> bool {
        let known = self.merge_queues.as_object().is_some_and(|q| !q.is_empty());
        let mut inbox = self.all(Tab::Inbox).iter();
        known || inbox.any(|r| r["state"] == MERGING)
    }

    /// Whether a key does anything here: those of the bots only once they are read.
    pub fn knows(&self, act: Act) -> bool {
        let on_home = self.tab == Tab::Home && self.page.is_none();
        match act {
            Act::Run | Act::Show(Tab::Bots) => self.bots_line.is_some(),
            Act::New | Act::Limits => !on_home,
            _ => on_home || !act.is_of_item(),
        }
    }

    fn paged(&self) -> bool {
        self.page.is_some() || self.bot.is_some()
    }

    /// The bot whose page is open, else the selected one.
    pub fn bot_at(&self) -> Option<&Value> {
        let open = self.bot.as_ref();
        match open {
            Some(open) => self.bots.iter().find(|b| bot_key(b) == *open),
            None if self.tab == Tab::Bots => self.bots.get(self.selected()),
            None => None,
        }
    }

    fn ask_bot(&mut self, act: Act) -> Option<Job> {
        let bot = self.bot_at()?;
        let act = match act {
            Act::Run => "run",
            _ if bot["paused"] == true => "resume",
            _ => "pause",
        };
        let (machine, id, repo) = bot_key(bot);
        if act == "run" && repo.is_empty() {
            let why = "No repo here is at auto: `chaperone queue level auto <its checkout>`";
            self.toast = Some((Err(why.into()), Instant::now()));
            return None;
        }
        let machine = self.other(&machine);
        (self.error, self.dialog_top) = (None, 0);
        self.dialog = Some(Dialog::Bot {
            act,
            machine,
            id,
            repo,
        });
        None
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
        self.machine_name(str(row, "machine"))
    }

    pub fn machine_name<'a>(&'a self, machine: &'a str) -> &'a str {
        match machine {
            UNNAMED => &self.host,
            name => name,
        }
    }

    /// This machine, then the others.
    pub fn all_machines(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&*self.machine).chain(self.machines.others())
    }

    /// The machine a job names: none for this one.
    fn other(&self, machine: &str) -> Option<String> {
        (machine != self.machine).then(|| machine.into())
    }

    /// The lane whose page is open, else the selected one's.
    pub fn at(&self) -> Option<LaneId<'_>> {
        let row = || lane_id(self.selected_row()?.1);
        let page = self.page.as_ref().map(|(m, work)| (m.as_str(), *work));
        page.or_else(row)
    }

    fn told(&self) -> Option<(String, i64)> {
        let asked = match &self.dialog {
            Some(Dialog::Merge { row, .. }) => lane_id(row),
            _ => None,
        };
        let asked = asked.map(|(machine, work)| (machine.into(), work));
        asked.or_else(|| self.page.clone())
    }

    pub fn page_here(&self) -> Option<i64> {
        let page = self.told().filter(|(m, _)| *m == self.machine);
        page.map(|(_, work)| work)
    }

    pub fn story(&self) -> Option<Result<&LaneStory, &str>> {
        if let Some(work) = self.page_here() {
            let page = self.data.as_ref()?.page.as_ref();
            let (_, story) = page.filter(|p| p.0 == work)?;
            return Some(story.as_deref().map_err(String::as_str));
        }
        let page = self.pages.get(&self.told()?)?;
        let story = page.story.as_ref().map(|(story, _)| Ok(&**story));
        story.or(page.error.as_deref().map(Err))
    }

    fn item(&self, act: Act) -> Option<&Value> {
        let (group, state) = match act {
            Act::Merge => ("ready", "ready"),
            Act::Overrule => ("choice", "chosen"),
            _ => ("question", "open"),
        };
        let selected = self.selected_row().filter(|_| self.page.is_none());
        let selected = selected.map(|(_, row)| row);
        let inbox = self.all(Tab::Inbox).iter();
        let of_lane = inbox.filter(|r| self.at().is_some_and(|l| lane_id(r) == Some(l)));
        (selected.into_iter().chain(of_lane)).find(|r| {
            let is = r["state"] == state || state == "open" && r["state"] == CLOSED;
            r["group"] == group && is && (act != Act::Merge || self.may_merge(r))
        })
    }

    /// Another machine's inbox and lanes are read apart: a merge needs both.
    fn may_merge(&self, row: &Value) -> bool {
        row["state"] == "ready" && lane_id(row).is_some_and(|l| self.lane(l).is_some())
    }

    pub fn opens(&self) -> Option<Tab> {
        let (tab, row) = self.selected_row().filter(|_| self.page.is_none())?;
        if row["group"] == "queue" && row["state"] == "not starting" {
            return Some(Tab::Queue);
        }
        if self.tab != Tab::Home || lane_id(row).is_some() {
            return None;
        }
        Some(tab)
    }

    pub fn asks_of<'a>(&'a self, lane: LaneId<'_>) -> impl Iterator<Item = &'a Value> {
        let rows = self.all(Tab::Inbox).iter();
        rows.filter(move |r| {
            lane_id(r) == Some(lane) && r["group"] != "choice" && r["group"] != "merged"
        })
    }

    pub fn waiting<'a>(&'a self, lane: LaneId<'_>) -> Option<&'a Value> {
        let asks = || self.asks_of(lane).filter(|r| r["group"] != "step");
        asks().find(|r| needs_owner(r)).or_else(|| asks().next())
    }

    pub fn lane(&self, lane: LaneId) -> Option<&Value> {
        let mut rows = self.all(Tab::Lanes).iter();
        rows.find(|r| lane_id(r) == Some(lane))
    }

    /// On Home, each machine's worst of its four readings, since Home shows all four.
    pub fn read(&self) -> BTreeMap<&str, &Value> {
        let daily = (self.tab == Tab::Home).then_some(&self.daily["machines"]);
        let reads = self.data.as_ref().map_or(&[][..], |d| match self.tab {
            Tab::Home => &d.read[..],
            Tab::Inbox => &d.read[..1],
            Tab::Lanes | Tab::Merges => &d.read[1..2],
            Tab::Queue => &d.read[2..],
            Tab::Usage | Tab::Bots => &[],
        });
        let age = |r: &Value| {
            (
                r["error"].is_string(),
                r["age_secs"].as_u64().unwrap_or(u64::MAX),
            )
        };
        let mut worst = BTreeMap::new();
        for (name, read) in (reads.iter().chain(daily))
            .filter_map(Value::as_object)
            .flatten()
        {
            let kept = worst.entry(name.as_str()).or_insert(read);
            if age(read) > age(kept) {
                *kept = read;
            }
        }
        worst
    }

    pub fn has_terminal(&self, lane: LaneId) -> bool {
        self.lane(lane)
            .is_some_and(|l| l["pane"].is_string() || !str(l, "workspace").is_empty())
    }

    pub fn offers(&self, act: Act) -> bool {
        match act {
            _ if self.typing => act == Act::Back,
            Act::Open if self.tab == Tab::Bots => self.bot.is_none() && self.bot_at().is_some(),
            Act::Open => self.page.is_none() && (self.at().is_some() || self.opens().is_some()),
            Act::Back => self.paged() || self.filtered(),
            Act::Answer | Act::Overrule | Act::Merge => self.item(act).is_some(),
            Act::Jump => self.at().is_some_and(|l| self.has_terminal(l)),
            Act::Earlier | Act::Later => self.neighbour(act == Act::Earlier).is_some(),
            Act::Remove => self.queued().is_some(),
            Act::FullSend => self.sendable().is_some(),
            Act::Run => self.bot_at().is_some(),
            Act::New => self.knows(act),
            Act::PutOff => !self.needs().is_empty(),
            Act::Yes | Act::No => {
                let needs = self.needs();
                needs.first().is_some_and(|r| match str(r, "group") {
                    "ready" if act == Act::Yes => self.may_merge(r),
                    group => matches!(group, "question" | "ready"),
                })
            }
            Act::Pause if self.tab == Tab::Bots => self.bot_at().is_some(),
            Act::Pause => {
                self.on_queue() && !self.state(&self.paused_machine())["limits"].is_null()
            }
            Act::Limits => self.on_queue(),
            Act::Level => {
                let known = |i| self.level(str(i, "repo"), str(i, "machine")).is_some();
                self.on_queue() && self.queued().is_none_or(known)
            }
            Act::Filter | Act::Repo => {
                self.page.is_none() && !matches!(self.tab, Tab::Usage | Tab::Bots)
            }
            _ => true,
        }
    }

    fn on_queue(&self) -> bool {
        self.tab == Tab::Queue && self.data.is_some()
    }

    pub fn filtered(&self) -> bool {
        self.typing || !self.filter.is_empty() || self.repo.is_some()
    }

    pub fn moves(&self) -> bool {
        let lanes = self.page.is_some() || matches!(self.tab, Tab::Home | Tab::Lanes);
        let reads = match &self.dialog {
            Some(Dialog::New(new)) => match new.step {
                Step::Repo => self.reading(&Read::Repos),
                Step::Issues => self.reading(&Read::Issues(new.repo.clone())),
                _ => false,
            },
            _ if self.tab == Tab::Merges => self.merge_queues.is_null(),
            _ if self.tab == Tab::Bots => self.bots.iter().any(|b| b["running"].is_object()),
            _ => self.tab == Tab::Usage && self.reading_plans(),
        };
        self.busy
            || reads
            || self.data.is_none()
            || (self.page.is_some() && self.story().is_none())
            || (lanes && self.rows(Tab::Lanes).iter().any(|r| works(r)))
    }

    pub fn load(&mut self, data: Result<Snapshot, String>) {
        let mut data = match data {
            Ok(data) => data,
            Err(why) => {
                let since = self.stale.take().map_or_else(Instant::now, |s| s.1);
                self.stale = Some((why, since));
                return;
            }
        };
        for row in data.inbox.iter_mut().chain(&mut data.queue) {
            row["says"] = says(row).into();
        }
        let (was, chosen) = (self.held(), self.chosen());
        self.data = Some(data);
        self.stale = None;
        self.choose(chosen);
        self.hold(was);
    }

    /// `aside`: no open dialog waits for it.
    pub fn done(&mut self, aside: bool, result: Result<String, String>) {
        self.others_read.clear();
        self.daily_read = None;
        self.pages.values_mut().for_each(|p| p.asked = None);
        if let (Some(Some((machine, paused))), Ok(_)) = (self.writing.pop_front(), &result) {
            let state = match machine == self.machine {
                true => self.data.as_mut().map(|d| &mut d.state),
                false => self.others.get_mut(&machine),
            };
            if let Some(state) = state {
                state["paused"] = paused.into();
            }
        }
        if !aside {
            self.busy = false;
            if matches!(self.dialog, Some(Dialog::Bot { .. })) {
                self.bots_acts += 1;
                self.bots_read = None;
            }
            if let Err(why) = result {
                (self.error, self.dialog_top) = (Some(why), usize::MAX);
                return;
            }
            self.dialog = None;
        }
        self.toast = Some((result, Instant::now()));
    }

    pub fn on(&mut self, event: Event) -> Option<Job> {
        let job = self.event(event)?;
        self.writing.push_back(match &job {
            Job::Pause(machine, pause) => {
                let machine = machine.as_ref().unwrap_or(&self.machine);
                Some((machine.clone(), *pause))
            }
            _ => None,
        });
        Some(job)
    }

    fn event(&mut self, event: Event) -> Option<Job> {
        let had = self.dialog.is_some();
        let job = self.takes(event);
        if !had && self.dialog.is_some() {
            self.opened = Some(Instant::now());
        }
        job
    }

    fn takes(&mut self, event: Event) -> Option<Job> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Paste(text) => {
                for c in text.trim_end().chars() {
                    self.insert(if c.is_control() { ' ' } else { c });
                }
                self.pick(|_| 0);
                None
            }
            Event::Mouse(mouse) => {
                self.mouse = Position::new(mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left)
                        if self.dialog.is_some()
                            && self.opened.is_some_and(|at| at.elapsed() < NO_CLICKS) =>
                    {
                        None
                    }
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
        if matches!(self.dialog, Some(Dialog::New(_) | Dialog::Limits { .. })) {
            return self.pick(|at| if down { at + 3 } else { at.saturating_sub(3) });
        }
        let top = match (&self.dialog, self.paged()) {
            (Some(_), _) => &mut self.dialog_top,
            (None, true) => &mut self.page_top,
            (None, false) => {
                self.scrolled[self.tab as usize] = true;
                &mut self.top[self.tab as usize]
            }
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
            Some(Dialog::New(_)) => return self.new_key(key, ctrl),
            Some(Dialog::Limits { .. }) => {
                return match key.code {
                    KeyCode::Left | Char('-' | 'h') => self.act(Act::Fewer),
                    KeyCode::Right | Char('+' | '=' | 'l') => self.act(Act::More),
                    KeyCode::Up | Char('k') => self.pick(|at| at.saturating_sub(1)),
                    KeyCode::Down | Char('j') => self.pick(|at| at + 1),
                    KeyCode::Enter => self.act(Act::Confirm),
                    Char('p') => self.act(Act::Pause),
                    KeyCode::Esc | Char('q') => self.act(Act::Cancel),
                    _ => None,
                };
            }
            Some(
                dialog @ (Dialog::Merge { .. }
                | Dialog::Remove { .. }
                | Dialog::FullSend { .. }
                | Dialog::Bot { .. }),
            ) => {
                // Home's `y` opens the merge, so a second one must not confirm it.
                let confirms = match dialog {
                    Dialog::Merge { .. } => KeyCode::Enter,
                    _ => Char('y'),
                };
                return match key.code {
                    code if code == confirms => self.act(Act::Confirm),
                    Char('a') => self.act(Act::Approve),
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
        let key = (KEYS.iter()).find(|k| k.keys.contains(&code) && self.knows(k.act))?;
        self.act(key.act)
    }

    fn insert(&mut self, c: char) {
        match &mut self.dialog {
            Some(Dialog::Answer { text, at, .. } | Dialog::New(New { text, at, .. }))
                if !self.busy =>
            {
                text.insert(*at, c);
                *at += 1;
            }
            None if self.typing => {
                self.filter.push(c);
                self.selected = Default::default();
                self.scrolled = Default::default();
            }
            _ => {}
        }
    }

    fn edit(&mut self, key: KeyEvent, ctrl: bool) -> Option<Job> {
        match key.code {
            KeyCode::Enter => return self.act(Act::Confirm),
            KeyCode::Esc => return self.act(Act::Cancel),
            KeyCode::Tab => return self.act(Act::Suggest),
            _ => {}
        }
        self.type_into(key, ctrl);
        None
    }

    /// The keys of every text field.
    fn type_into(&mut self, key: KeyEvent, ctrl: bool) {
        if let (Char(c), false) = (key.code, ctrl) {
            return self.insert(c);
        }
        let Some(Dialog::Answer { text, at, .. } | Dialog::New(New { text, at, .. })) =
            &mut self.dialog
        else {
            return;
        };
        if self.busy {
            return;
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
    }

    fn new_key(&mut self, key: KeyEvent, ctrl: bool) -> Option<Job> {
        match key.code {
            KeyCode::Enter => return self.act(Act::Confirm),
            KeyCode::Esc => return self.act(Act::Cancel),
            KeyCode::Tab => return self.act(Act::Mark),
            KeyCode::Up => return self.pick(|at| at.saturating_sub(1)),
            KeyCode::Down => return self.pick(|at| at + 1),
            KeyCode::PageUp => return self.pick(|at| at.saturating_sub(10)),
            KeyCode::PageDown => return self.pick(|at| at + 10),
            Char('t') if ctrl => return self.act(Act::Write),
            _ => {}
        }
        let was = self.typed();
        self.type_into(key, ctrl);
        if self.typed() != was {
            self.pick(|_| 0);
        }
        None
    }

    fn typed(&self) -> String {
        match &self.dialog {
            Some(Dialog::New(new)) => new.typed(),
            _ => String::new(),
        }
    }

    /// Moves the selection of the open dialog's list.
    fn pick(&mut self, to: impl Fn(usize) -> usize) -> Option<Job> {
        let rows = match &self.dialog {
            Some(Dialog::New(new)) => match new.step {
                Step::Repo => self.repo_choices(&new.typed()).len(),
                Step::Issues => self.issue_choices(new).len(),
                Step::Label | Step::Write => 0,
            },
            Some(Dialog::Limits { rows, .. }) => rows.len(),
            _ => return None,
        };
        if let Some(Dialog::New(New { selected, .. }) | Dialog::Limits { selected, .. }) =
            &mut self.dialog
        {
            *selected = to(*selected).min(rows.saturating_sub(1));
        }
        None
    }

    fn act(&mut self, act: Act) -> Option<Job> {
        let last = self.rows(self.tab).len().saturating_sub(1);
        let screen = self.height.saturating_sub(2).max(1);
        let of_item = act.is_of_item() || (act.is_of_row() && self.selected() == 0);
        match act {
            _ if self.tab == Tab::Home
                && self.page.is_none()
                && of_item
                && !self.drew_the_item() =>
            {
                let why = "Another item is here now: read it, then press the key again";
                self.toast = Some((Err(why.into()), Instant::now()));
            }
            _ if self.tab == Tab::Home
                && self.page.is_none()
                && !self.typing
                && act != Act::Back
                && !self.offers(act) =>
            {
                let why = match act.is_of_row() {
                    _ if of_item && self.needs().is_empty() => "Nothing waits for you here",
                    _ if act == Act::Yes && self.offers(Act::No) => {
                        "It cannot be merged from here yet: ↵ opens it"
                    }
                    _ if act.is_of_item() => "This one takes no yes or no: ↵ opens it",
                    true => "Not on this row: the bar below shows the keys that work on it",
                    false => "That key works on the Queue page: 3 opens it",
                };
                self.toast = Some((Err(why.into()), Instant::now()));
            }
            Act::Yes | Act::No | Act::PutOff => return self.on_item(act),
            Act::Up => self.step(|at| at.saturating_sub(1), last),
            Act::Down => self.step(|at| at.saturating_add(1), last),
            Act::PageUp => self.step(|at| at.saturating_sub(screen), last),
            Act::PageDown => self.step(|at| at.saturating_add(screen), last),
            Act::First => self.step(|_| 0, last),
            Act::Last => self.step(|_| usize::MAX, last),
            Act::Row(at) if at == self.selected() => return self.act(Act::Open),
            Act::Row(at) => self.select(at.min(last)),
            Act::Next | Act::Previous => {
                let shown = TABS.len() - usize::from(!self.knows(Act::Show(Tab::Bots)));
                let by = if act == Act::Next { 1 } else { shown - 1 };
                return self.act(Act::Show(TABS[(self.tab as usize + by) % shown]));
            }
            Act::Show(tab) => (self.tab, self.page, self.bot) = (tab, None, None),
            Act::Open if self.opens().is_some() => {
                let (tab, row) = (self.opens()?, identity(self.selected_row()?.1));
                let rows = self.rows(tab);
                let same = rows.iter().position(|r| identity(r) == row);
                self.act(Act::Show(tab));
                if let Some(at) = same {
                    self.select(at);
                }
            }
            Act::Open if self.tab == Tab::Bots => {
                if let (None, Some(bot)) = (&self.bot, self.bot_at()) {
                    (self.bot, self.page_top) = (Some(bot_key(bot)), 0);
                }
            }
            Act::Open if self.page.is_none() => {
                let lane = self.at().map(|(machine, work)| (machine.into(), work));
                (self.page, self.page_top) = (lane, 0);
            }
            Act::Open => {}
            Act::Back if self.paged() => (self.page, self.bot) = (None, None),
            Act::Back => {
                self.filter.clear();
                (self.typing, self.repo) = (false, None);
            }
            Act::Filter | Act::Repo if self.tab == Tab::Bots => {}
            Act::Filter => (self.typing, self.page) = (true, None),
            Act::Repo => self.next_repo(),
            Act::Help => (self.dialog, self.dialog_top) = (Some(Dialog::Help), 0),
            Act::Quit => self.quit = true,
            Act::Answer | Act::Overrule | Act::Merge if !self.offers(act) => {
                let none = match act {
                    Act::Merge => "This lane is not ready to merge",
                    Act::Overrule => {
                        "This row is no choice made for you, or you overruled it already"
                    }
                    _ => "This lane has no open question",
                };
                self.toast = Some((Err(none.into()), Instant::now()));
            }
            Act::Answer | Act::Overrule => {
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
                (self.error, self.dialog_top, self.github) = (None, 0, None);
                self.asked.retain(|r| !matches!(r, Read::BeforeMerge(..)));
                self.dialog = Some(Dialog::Merge { row, lane });
            }
            Act::Jump => {
                let lane = self.lane(self.at()?)?;
                let pane = lane["pane"].as_str().map(String::from);
                let workspace = str(lane, "workspace").to_string();
                let machine = str(lane, "machine").to_string();
                if let Ok(Some(remote)) = self.machines.remote(Some(&machine)) {
                    self.visit = Some((machine, remote.herdr(pane.as_deref(), &workspace)));
                    return None;
                }
                self.toast = Some((Ok("Asking Herdr".into()), Instant::now()));
                return Some(Job::Jump { pane, workspace });
            }
            Act::New => {
                self.error = None;
                self.asked.remove(&Read::Repos);
                self.dialog = Some(Dialog::New(New::default()));
            }
            Act::Run => return self.ask_bot(act),
            Act::Pause if self.tab == Tab::Bots => return self.ask_bot(act),
            Act::Pause | Act::Limits | Act::Level if !self.on_queue() => {}
            Act::Earlier => return self.move_item(true),
            Act::Later => return self.move_item(false),
            Act::Remove => {
                let item = self.queued()?;
                let key = str(item, "key").to_string();
                let machine = self.other(str(item, "machine"));
                (self.error, self.dialog_top) = (None, 0);
                self.dialog = Some(Dialog::Remove { machine, key });
            }
            Act::FullSend => {
                let row = self.sendable()?;
                if row["full_send"].is_object() {
                    return Some(self.full_send(row, false));
                }
                let row = row.clone();
                (self.error, self.dialog_top) = (None, 0);
                self.dialog = Some(Dialog::FullSend { row });
            }
            Act::Pause => {
                if let Some((repo, machine, paused)) = self.level_row() {
                    let (machine, repo) = (self.other(machine), repo.to_string());
                    return Some(Job::Orchestrator(machine, repo, !paused));
                }
                return self.pause();
            }
            Act::Limits | Act::Level => {
                let levels = act == Act::Level;
                (self.error, self.dialog_top) = (None, 0);
                let (rows, mut selected) = (self.limits(levels), 0);
                if let Some(item) = self.queued().filter(|_| levels) {
                    let (repo, machine) = (str(item, "repo"), str(item, "machine"));
                    let same = |r: &str| r.eq_ignore_ascii_case(repo);
                    let is =
                        |r: &Limit| r.machine == machine && r.repo.as_deref().is_some_and(same);
                    let Some(at) = rows.iter().position(is) else {
                        self.toast = Some((Err(not_read(machine)), Instant::now()));
                        return None;
                    };
                    selected = at;
                }
                self.dialog = Some(Dialog::Limits {
                    rows,
                    selected,
                    levels,
                });
            }
            Act::Pick(at) => {
                self.pick(|_| at);
                match &self.dialog {
                    Some(Dialog::New(new)) if new.step == Step::Repo => {
                        return self.act(Act::Confirm);
                    }
                    Some(Dialog::New(_)) => return self.act(Act::Mark),
                    _ => {}
                }
            }
            Act::Fewer | Act::More => {
                if let Some(Dialog::Limits {
                    rows,
                    selected,
                    levels,
                }) = &mut self.dialog
                    && let Some(row) = rows.get_mut(*selected)
                    && !self.busy
                {
                    row.now = match (row.now, act) {
                        (Some(n), Act::More) if *levels && n + 1 == Level::ALL.len() as u32 => {
                            Some(n)
                        }
                        (Some(n), Act::More) => Some(n + 1),
                        (Some(n), _) => Some(n.saturating_sub(1)),
                        (None, Act::More) => Some(1),
                        (None, _) => None,
                    };
                }
            }
            Act::Mark => self.mark(),
            Act::Write if self.opens_orchestrator() => {
                let job = self.forward(true);
                (self.busy, self.error) = (job.is_some(), None);
                return job;
            }
            Act::Write => {
                if let Some(Dialog::New(new)) = &mut self.dialog
                    && new.step == Step::Issues
                {
                    (self.error, new.step) = (None, Step::Write);
                }
            }
            Act::Suggest => self.suggest(),
            Act::Cancel if self.busy => {}
            Act::Cancel if self.step_back() => {}
            Act::Cancel => self.dialog = None,
            Act::Approve => {
                let Some(Dialog::Merge { row, lane }) = &self.dialog else {
                    return None;
                };
                if self.busy {
                    return None;
                }
                let job = Job::Approve {
                    machine: self.other(str(row, "machine")),
                    work: row["work_id"].as_i64()?,
                    head: str(&lane["handoff"]["handoff"], "commit").into(),
                };
                (self.busy, self.error) = (true, None);
                return Some(job);
            }
            Act::Confirm if self.busy => {}
            Act::Confirm => {
                let job = match &self.dialog {
                    Some(Dialog::Answer { text, .. }) if text.iter().all(|c| *c == ' ') => None,
                    Some(Dialog::Answer { row, text, .. }) => {
                        let text = text.iter().collect::<String>().trim().to_string();
                        let id = row["id"].as_i64()?;
                        let machine = row["machine"].as_str().map(String::from);
                        let job = match row["group"] == "choice" {
                            true => Job::Overrule { machine, id, text },
                            false => Job::Answer { machine, id, text },
                        };
                        Some(job)
                    }
                    Some(Dialog::Merge { row, lane }) => Some(Job::Merge {
                        machine: self.other(str(row, "machine")),
                        work: row["work_id"].as_i64()?,
                        head: str(&lane["handoff"]["handoff"], "commit").into(),
                    }),
                    Some(Dialog::Remove { machine, key }) => Some(Job::Remove {
                        machine: machine.clone(),
                        key: key.clone(),
                    }),
                    Some(Dialog::FullSend { row }) => Some(self.full_send(row, true)),
                    Some(Dialog::Bot {
                        act,
                        machine,
                        id,
                        repo,
                    }) => Some(Job::Bot {
                        machine: machine.clone(),
                        act,
                        id: id.clone(),
                        repo: repo.clone(),
                    }),
                    Some(Dialog::Limits { rows, levels, .. }) => {
                        let changed = rows.iter().filter(|r| r.now != r.was);
                        let changed: Vec<_> = changed
                            .filter_map(|r| Some((self.other(&r.machine), r.repo.clone(), r.now?)))
                            .collect();
                        if changed.is_empty() {
                            self.dialog = None;
                            return None;
                        }
                        Some(match levels {
                            false => Job::Limit(changed),
                            true => Job::Level(
                                (changed.into_iter())
                                    .filter_map(|(m, r, n)| Some((m, r?, Level::ALL[n as usize])))
                                    .collect(),
                            ),
                        })
                    }
                    Some(Dialog::New(_)) => {
                        self.error = None;
                        let job = self.forward(false);
                        self.busy = job.is_some();
                        return job;
                    }
                    _ => None,
                };
                (self.busy, self.error) = (job.is_some(), None);
                return job;
            }
        }
        None
    }

    /// Answers, merges or puts off the item Home shows, by the acts of the Inbox.
    fn on_item(&mut self, act: Act) -> Option<Job> {
        let (row, others) = (
            self.needs().first().copied()?.clone(),
            self.needs().len() - 1,
        );
        self.select(0);
        let merges = row["group"] == "ready";
        if act == Act::Yes && merges {
            return self.act(Act::Merge);
        }
        if act == Act::PutOff || merges {
            let id = item(&row);
            self.later.retain(|l| *l != id);
            self.later.push(id);
            self.drawn = None;
            let not = if act == Act::No { "Not merged. " } else { "" };
            let then = match others {
                0 => "Nothing else waits for you".into(),
                n => format!(
                    "It comes back after the {n} other{}",
                    if n == 1 { "" } else { "s" }
                ),
            };
            self.toast = Some((Ok(format!("{not}{then}")), Instant::now()));
            return None;
        }
        let options = row["options"].as_array().map_or(&[][..], Vec::as_slice);
        let mut options_no = options.iter().filter_map(Value::as_str);
        let no = options_no.find(|o| starts_with(o, "no"));
        // An older chaperone takes any answer but an option as a yes to the command.
        let older = row["decide"]["plan"].is_null();
        if act == Act::No && no.is_none() && older && !row["act"].is_null() {
            let name = self.machine_name(str(&row, "machine"));
            let why =
                format!("Not answered: {name} could take a no as a yes. Update its chaperone");
            self.toast = Some((Err(why), Instant::now()));
            return None;
        }
        self.act(Act::Answer);
        if let Some(Dialog::Answer { text, at, .. }) = &mut self.dialog {
            let yeses = options
                .iter()
                .filter(|o| o.as_str().is_some_and(|o| starts_with(o, "yes")));
            let plan = decide(&row).is_some_and(|d| d.plan);
            let takes_yes = yeses.count() == 1 || (options.is_empty() && plan);
            let said = match act {
                Act::No => no.unwrap_or("no"),
                _ if takes_yes || !row["act"].is_null() => "yes",
                _ => str(&row, "recommendation"),
            };
            (*text, *at) = (said.chars().collect(), said.chars().count());
        }
        None
    }

    fn step(&mut self, to: impl Fn(usize) -> usize, last: usize) {
        if self.paged() {
            self.page_top = to(self.page_top);
        } else if self.tab == Tab::Usage {
            let top = &mut self.top[Tab::Usage as usize];
            *top = to(*top);
        } else {
            self.select(to(self.selected()).min(last));
        }
    }

    fn select(&mut self, at: usize) {
        self.selected[self.tab as usize] = at;
        self.scrolled[self.tab as usize] = false;
    }

    fn next_repo(&mut self) {
        let tabs = TABS.into_iter().filter(|t| *t != Tab::Bots);
        let mut repos: Vec<&str> = tabs.flat_map(|t| self.all(t)).map(repo_name).collect();
        repos.sort_unstable();
        repos.dedup();
        let at = repos.iter().position(|r| Some(*r) == self.repo.as_deref());
        let next = repos.get(at.map_or(0, |i| i + 1)).map(|r| r.to_string());
        self.repo = next;
        self.selected = Default::default();
        self.scrolled = Default::default();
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

    /// A machine's limits, running lanes, repos and pause: null until read.
    pub fn state(&self, machine: &str) -> &Value {
        let state = match machine == self.machine {
            true => self.data.as_ref().map(|d| &d.state),
            false => self.others.get(machine),
        };
        state.unwrap_or(&Value::Null)
    }

    /// Whose queue `p` pauses: the selected row's.
    pub fn paused_machine(&self) -> String {
        match &self.dialog {
            Some(Dialog::Limits { rows, selected, .. }) => rows.get(*selected).map(|r| &*r.machine),
            _ => self.queued().map(|i| str(i, "machine")),
        }
        .unwrap_or(&self.machine)
        .into()
    }

    pub fn level_row(&self) -> Option<(&str, &str, bool)> {
        let Some(Dialog::Limits {
            rows,
            selected,
            levels: true,
        }) = &self.dialog
        else {
            return None;
        };
        let row = rows.get(*selected)?;
        let (repo, machine) = (row.repo.as_deref()?, &*row.machine);
        Some((repo, machine, self.orchestrator_paused(repo, machine)))
    }

    pub fn orchestrator_paused(&self, repo: &str, machine: &str) -> bool {
        self.all(Tab::Inbox).iter().any(|r| {
            r["group"] == "queue"
                && r["state"] == "paused"
                && str(r, "machine") == machine
                && str(r, "repo").eq_ignore_ascii_case(repo)
        })
    }

    fn pause(&mut self) -> Option<Job> {
        let machine = self.paused_machine();
        let other = self.other(&machine);
        if self.state(&machine)["limits"].is_null() {
            self.toast = Some((Err(not_read(&machine)), Instant::now()));
            return None;
        }
        Some(Job::Pause(other, !self.is_paused(&machine)))
    }

    /// As last read, or as the newest write under way will leave it.
    pub fn is_paused(&self, machine: &str) -> bool {
        let mut newest = self.writing.iter().rev().flatten();
        match newest.find(|(m, _)| m == machine) {
            Some((_, pause)) => *pause,
            None => self.state(machine)["paused"] == true,
        }
    }

    /// The selected item of the queue, when it is on the screen.
    pub fn queued(&self) -> Option<&Value> {
        let (pane, item) = self.selected_row()?;
        (pane == Tab::Queue && self.page.is_none()).then_some(item)
    }

    /// The queue item or open lane that full send is turned on or off for.
    pub fn sendable(&self) -> Option<&Value> {
        self.queued().or_else(|| self.lane(self.at()?))
    }

    /// Two open lanes can have one key, so a lane goes by its work id.
    fn full_send(&self, row: &Value, on: bool) -> Job {
        let work = row["work_id"].as_i64().map(|id| id.to_string());
        Job::FullSend {
            machine: self.other(str(row, "machine")),
            name: work.unwrap_or_else(|| str(row, "key").into()),
            on,
        }
    }

    fn neighbour(&self, earlier: bool) -> Option<(usize, &Value)> {
        let machine = &self.queued()?["machine"];
        let to = match earlier {
            true => self.selected().checked_sub(1)?,
            false => self.selected() + 1,
        };
        let (pane, row) = *self.placed(self.tab).get(to)?;
        (pane == Tab::Queue && row["machine"] == *machine).then_some((to, row))
    }

    fn move_item(&mut self, earlier: bool) -> Option<Job> {
        let item = self.queued()?;
        let (key, machine) = (str(item, "key").to_string(), item["machine"].clone());
        let (to, past) = self.neighbour(earlier)?;
        let past = str(past, "key").to_string();
        let other = self.other(machine.as_str().unwrap_or_default());
        let items = &mut self.data.as_mut()?.queue;
        let at = |items: &[Value], key: &str| {
            let mut all = items.iter();
            all.position(|i| i["key"] == key && i["machine"] == machine)
        };
        let item = items.remove(at(items, &key)?);
        let past = at(items, &past)?;
        let to_row = if earlier { past } else { past + 1 };
        let next = items.get(to_row).filter(|i| i["machine"] == machine);
        let before = next.map(|i| str(i, "key").to_string());
        items.insert(to_row, item);
        self.select(to);
        Some(Job::Move {
            machine: other,
            key,
            before,
        })
    }

    fn limits(&self, levels: bool) -> Vec<Limit> {
        let read = if levels { "levels" } else { "limits" };
        let known = |m: &&str| !self.state(m)[read].is_null();
        let machines = self.all_machines().filter(known);
        machines.flat_map(|m| self.limits_of(m, levels)).collect()
    }

    fn limits_of(&self, machine: &str, levels: bool) -> Vec<Limit> {
        let limits = &self.state(machine)["limits"];
        let set = |v: &Value| v.as_u64().map(|n| n as u32);
        let mut names: Vec<String> = Vec::new();
        for repos in [
            &limits["repos"],
            &self.state(machine)["repos"],
            &self.state(machine)["levels"],
        ] {
            names.extend(
                repos
                    .as_object()
                    .into_iter()
                    .flat_map(|r| r.keys().cloned()),
            );
        }
        let queued = self.all(Tab::Queue).iter();
        let queued = queued.filter(|i| str(i, "machine") == machine);
        let running = self.state(machine)["running"].as_array();
        let repos = queued.chain(running.into_iter().flatten());
        let repos = repos.map(|i| str(i, "repo").to_lowercase());
        names.extend(repos.filter(|r| !r.is_empty()));
        names.sort_unstable();
        names.dedup();
        let whole = set(&limits["machine"]);
        let mut rows = vec![Limit {
            machine: machine.into(),
            repo: None,
            was: whole,
            now: whole,
        }];
        rows.retain(|_| !levels);
        rows.extend(names.into_iter().map(|repo| {
            let was = match levels {
                true => self.level(&repo, machine).map(|l| l as u32),
                false => set(&limits["repos"][&repo]),
            };
            Limit {
                machine: machine.into(),
                repo: Some(repo),
                was,
                now: was,
            }
        }));
        rows
    }

    pub fn level(&self, repo: &str, machine: &str) -> Option<Level> {
        let levels = self.state(machine)["levels"].as_object()?;
        match levels.get(&repo.to_lowercase()) {
            Some(level) => Level::named(level.as_str()?),
            None => Some(Level::Off),
        }
    }

    /// Every repo known here or on GitHub that has `search` in its name, once
    /// for each machine it may run on: the one typed in full, those switched
    /// on, the rest, and last a typed one that is not known.
    pub fn repo_choices<'a>(&'a self, typed: &'a str) -> Vec<(&'a str, &'a str)> {
        let known = [Tab::Lanes, Tab::Queue].map(|t| self.all(t));
        let known = known.into_iter().flatten().map(|r| str(r, "repo"));
        let on = self.all_machines();
        let on = on.filter_map(|m| self.state(m)["levels"].as_object());
        let on = on.flat_map(|repos| repos.keys().map(String::as_str));
        let github = self.repos.iter().flatten().flatten();
        let github = github.map(|r| str(r, "full_name"));
        let (mut seen, search) = (HashSet::new(), typed.to_lowercase());
        let mut names: Vec<&str> = known
            .chain(github)
            .chain(on)
            .filter(|r| !r.is_empty() && r.to_lowercase().contains(&search))
            .filter(|r| seen.insert(r.to_lowercase()))
            .collect();
        let new = is_repo(typed) && !names.iter().any(|r| r.eq_ignore_ascii_case(typed));
        names.extend(new.then_some(typed));
        let mut choices: Vec<(&str, &str)> = names
            .into_iter()
            .flat_map(|r| {
                let may = |m: &&str| self.machines.may_run(r, Some(m)).is_ok();
                self.all_machines().filter(may).map(move |m| (r, m))
            })
            .collect();
        choices.sort_by_key(|(r, m)| {
            let place = match r.eq_ignore_ascii_case(typed) {
                true => 2 * u8::from(new),
                false => 1,
            };
            (place, self.level(r, m) != Some(Level::Auto))
        });
        choices
    }

    /// The open issues that have the typed text, the one with that number
    /// first, and a typed key that is not among them.
    pub fn issue_choices(&self, new: &New) -> Vec<Issue> {
        let typed = new.typed();
        let read = self.issues.get(&new.repo).unwrap_or(&Value::Null);
        let issue = |key: String, title: &str, about: String| Issue {
            taken: issues::taken(&key, self.all(Tab::Queue), self.all(Tab::Lanes)),
            title: title.into(),
            key,
            about,
        };
        let row = |i: &Value| {
            let about = match str(i, "state") {
                "open" => issues::labels(i),
                state => state.into(),
            };
            issue(str(i, "key").into(), str(i, "title"), about)
        };
        let listed = issues::search(read, &typed);
        let mut found: Vec<Issue> = listed.iter().copied().map(row).collect();
        if let Some(key) = issues::typed_key(read, &typed)
            && !listed.first().is_some_and(|i| issues::same(i, &key))
        {
            let number = issues::number(&typed).is_some();
            let meant = number && (read["cut"] == true || typed.starts_with('#'));
            let at = if meant { 0 } else { found.len() };
            let typed = issue(key, "not in the list: send this key", String::new());
            found.insert(at, typed);
        }
        found
    }

    pub fn title(&self, key: &str) -> &str {
        let queued = || self.data.iter().flat_map(|d| &d.queue);
        match self.read_title(key) {
            "" => (queued().filter(|i| issues::same(i, key)))
                .map(|i| str(i, "title"))
                .find(|t| !t.is_empty())
                .unwrap_or_default(),
            read => read,
        }
    }

    fn read_title(&self, key: &str) -> &str {
        let all = self
            .issues
            .values()
            .filter_map(|read| read["items"].as_array());
        let mut same = all.flatten().filter(|i| issues::same(i, key));
        same.next().map_or("", |i| str(i, "title"))
    }

    fn mark(&mut self) {
        let Some(Dialog::New(new)) = &self.dialog else {
            return;
        };
        if new.step != Step::Issues || self.busy {
            return;
        }
        let Some(issue) = self.issue_choices(new).into_iter().nth(new.selected) else {
            return;
        };
        self.error = issue.taken.map(|why| format!("{} is {why}", issue.key));
        if let (Some(Dialog::New(new)), None) = (&mut self.dialog, issue.taken) {
            match new.marked.iter().position(|k| *k == issue.key) {
                Some(at) => drop(new.marked.remove(at)),
                None => new.marked.push(issue.key),
            }
        }
    }

    /// `esc` in the dialog that sends work: one step back, or false to close it.
    fn step_back(&mut self) -> bool {
        let Some(Dialog::New(new)) = &mut self.dialog else {
            return false;
        };
        let to = match new.step {
            Step::Repo => return false,
            Step::Issues => Step::Repo,
            Step::Label | Step::Write => Step::Issues,
        };
        if to == Step::Repo {
            new.marked.clear();
        }
        new.go(to);
        self.error = None;
        true
    }

    pub fn opens_orchestrator(&self) -> bool {
        let Some(Dialog::New(new)) = self.dialog.as_ref().filter(|_| !self.busy) else {
            return false;
        };
        new.step == Step::Write && self.error.as_ref().is_some_and(|e| e.contains(NONE_OPEN))
    }

    fn forward(&mut self, open: bool) -> Option<Job> {
        let Some(Dialog::New(new)) = &self.dialog else {
            return None;
        };
        let typed = new.typed();
        match new.step {
            Step::Repo => {
                let choices = self.repo_choices(&typed);
                let (repo, machine) = choices.get(new.selected)?;
                let (repo, machine) = (repo.to_string(), machine.to_string());
                self.issues_read.remove(&repo);
                if let Some(Dialog::New(new)) = &mut self.dialog {
                    (new.repo, new.machine) = (repo, machine);
                    new.go(Step::Issues);
                }
                None
            }
            Step::Issues => {
                if new.marked.is_empty() {
                    self.mark();
                }
                if let Some(Dialog::New(new)) = &mut self.dialog
                    && !new.marked.is_empty()
                {
                    new.go(Step::Label);
                }
                None
            }
            Step::Label => Some(Job::Send {
                machine: self.other(&new.machine),
                repo: new.repo.clone(),
                keys: new.marked.clone(),
                label: Some(typed).filter(|l| !l.is_empty()),
            }),
            Step::Write => (!typed.is_empty()).then(|| Job::Write {
                machine: self.other(&new.machine),
                repo: new.repo.clone(),
                text: typed,
                start: open,
            }),
        }
    }

    fn reading(&self, read: &Read) -> bool {
        self.asked.contains(read)
            && match read {
                Read::Repos => self.repos.is_none(),
                Read::Issues(repo) => !self.issues.contains_key(repo),
                Read::Plans(_) | Read::KeptPlans | Read::MergeQueues | Read::Bots(..) => true,
                Read::Daily(_) => true,
                Read::State(_) | Read::Lane(..) | Read::BeforeMerge(..) => true,
            }
    }

    pub fn reading_plans(&self) -> bool {
        self.asked
            .iter()
            .any(|r| matches!(r, Read::Plans(_) | Read::KeptPlans))
    }

    /// A repo's issues when never read, or again after a while when what was
    /// read lacks something.
    fn issues_due(&self, repo: &str, lacks: bool) -> Option<Read> {
        let read = self.issues_read.get(repo);
        read.is_none_or(|t| lacks && t.elapsed() > REREAD_ISSUES)
            .then(|| Read::Issues(repo.into()))
    }

    /// The slow reads the screen needs and nobody has asked for yet.
    pub fn wants(&mut self) -> Vec<Read> {
        let mut wants = Vec::new();
        match &self.dialog {
            Some(Dialog::New(new)) if new.step == Step::Repo => wants.push(Read::Repos),
            Some(Dialog::New(new)) => {
                let read = self.issues.get(&new.repo);
                let failed = read.is_some_and(|r| !r["error"].is_null());
                wants.extend(self.issues_due(&new.repo, failed));
            }
            Some(Dialog::Merge { row, lane }) => {
                let head = str(&lane["handoff"]["handoff"], "commit");
                wants.push(Read::BeforeMerge(str(row, "pr").into(), head.into()));
            }
            _ => {}
        }
        if self.tab == Tab::Queue {
            let items = self.all(Tab::Queue).iter();
            wants.extend(items.filter_map(|i| {
                let key = str(i, "key");
                let of = key.split_once('#').filter(|_| pr_ref_ok(key));
                let repo = of.map_or(str(i, "repo"), |k| k.0);
                self.issues_due(repo, self.read_title(key).is_empty())
            }));
        }
        if self.tab == Tab::Queue || matches!(self.dialog, Some(Dialog::New(_))) {
            let due = |m: &&str| {
                let read = self.others_read.get(*m);
                read.is_none_or(|t| t.elapsed() > REREAD_STATES)
            };
            let due = self.machines.others().filter(due);
            wants.extend(due.map(|m| Read::State(m.into())));
        }
        if let Some((machine, work)) = self.told().filter(|(m, _)| *m != self.machine) {
            let asked = self.pages.get(&(machine.clone(), work));
            let asked = asked.and_then(|p| p.asked);
            if asked.is_none_or(|t| t.elapsed() > REREAD_STATES) {
                wants.push(Read::Lane(machine, work));
            }
        }
        let due = |read: Option<Instant>, every| read.is_none_or(|t| t.elapsed() > every);
        if self.tab == Tab::Usage && !self.reading_plans() {
            if self.plans.is_none() && self.plans_error.is_none() {
                wants.push(Read::Plans(u32::MAX));
            } else if due(self.plans_read, REREAD_PLANS) {
                wants.push(Read::Plans(REREAD_PLANS.as_secs() as u32));
            }
        }
        if self.tab == Tab::Home
            && !self.reading_plans()
            && due(self.kept_plans_read, REREAD_KEPT_PLANS)
        {
            wants.push(Read::KeptPlans);
        }
        let reading = self.asked.iter().any(|r| matches!(r, Read::Daily(_)));
        if self.tab == Tab::Home
            && self.data.is_some()
            && !reading
            && due(self.daily_read, REREAD_DAILY)
        {
            wants.push(Read::Daily(self.counts()));
        }
        if self.tab == Tab::Merges && due(self.merge_queues_read, REREAD_MERGE_QUEUES) {
            wants.push(Read::MergeQueues);
        }
        if matches!(self.tab, Tab::Home | Tab::Bots) && due(self.bots_read, REREAD_BOTS) {
            wants.push(Read::Bots(self.bots_known, self.bots_acts));
        }
        wants.retain(|w| self.asked.insert(w.clone()));
        wants
    }

    /// The repo and machine, or the issue, under the picker's highlight.
    fn chosen(&self) -> Option<(String, String)> {
        let Some(Dialog::New(new)) = &self.dialog else {
            return None;
        };
        self.choices(new).into_iter().nth(new.selected)
    }

    fn choices(&self, new: &New) -> Vec<(String, String)> {
        match new.step {
            Step::Repo => {
                let typed = new.typed();
                let repos = self.repo_choices(&typed).into_iter();
                repos.map(|(r, m)| (r.into(), m.into())).collect()
            }
            Step::Issues => {
                let issues = self.issue_choices(new).into_iter();
                issues.map(|i| (i.key, String::new())).collect()
            }
            Step::Label | Step::Write => Vec::new(),
        }
    }

    /// Puts the highlight back on `was` after a read changed the list. The
    /// best match of a typed repo stays the first row, whichever that is now.
    fn choose(&mut self, was: Option<(String, String)>) {
        if let (Some(Dialog::New(new)), Some(was)) = (&self.dialog, was) {
            if new.step == Step::Repo && new.selected == 0 && !new.text.is_empty() {
                return;
            }
            let at = self.choices(new).iter().position(|c| *c == was);
            let at = at.unwrap_or(new.selected);
            self.pick(|_| at);
        }
    }

    pub fn found(&mut self, read: Read, rows: Result<Vec<Value>, String>) {
        let (was, chosen) = (self.held(), self.chosen());
        self.keep(read, rows);
        self.choose(chosen);
        self.hold(was);
    }

    fn keep(&mut self, read: Read, rows: Result<Vec<Value>, String>) {
        match read {
            Read::Repos => self.repos = Some(rows),
            Read::Issues(ref repo) => {
                self.asked.remove(&read);
                let repo = repo.clone();
                self.issues_read.insert(repo.clone(), Instant::now());
                let read = match rows {
                    Ok(mut rows) => rows.pop().unwrap_or_default(),
                    Err(why) => json!({ "error": why }),
                };
                let kept = self.issues.get(&repo);
                if read["error"].is_null() || !kept.is_some_and(|r| r["error"].is_null()) {
                    self.issues.insert(repo, read);
                }
            }
            Read::State(ref machine) => {
                self.asked.remove(&read);
                self.others_read.insert(machine.clone(), Instant::now());
                let state = self.others.entry(machine.clone()).or_default();
                match rows {
                    Ok(mut rows) => *state = rows.pop().unwrap_or_default(),
                    Err(why) => state["error"] = why.into(),
                }
            }
            Read::Lane(ref machine, work) => {
                self.asked.remove(&read);
                let page = self.pages.entry((machine.clone(), work)).or_default();
                page.asked = Some(Instant::now());
                let data = rows.map(|mut rows| rows.pop().unwrap_or_default());
                let story = data.and_then(crate::lane::story);
                page.error = story.as_ref().err().cloned();
                if let Ok(story) = story {
                    page.story = Some((Box::new(story), Instant::now()));
                }
            }
            Read::BeforeMerge(..) if !self.asked.contains(&read) => {}
            Read::BeforeMerge(..) => {
                let read = |v| serde_json::from_value(v).unwrap_or_default();
                self.github = rows.ok().map(|rows| rows.into_iter().map(read).collect());
            }
            Read::MergeQueues => {
                self.asked.remove(&read);
                self.merge_queues_read = Some(Instant::now());
                self.merge_queues_error = rows.as_ref().err().cloned();
                if let Some(read) = rows.ok().and_then(|mut rows| rows.pop()) {
                    self.keep_merges(read);
                }
            }
            Read::Daily(_) => {
                self.asked.remove(&read);
                self.daily_read = Some(Instant::now());
                self.daily_error = rows.as_ref().err().cloned();
                if let Some(daily) = rows.ok().and_then(|mut rows| rows.pop()) {
                    self.daily = daily;
                }
            }
            // From before an action, so it may show the bot as it was.
            Read::Bots(_, acts) if acts != self.bots_acts => drop(self.asked.remove(&read)),
            Read::Bots(live, _) => {
                self.asked.remove(&read);
                self.bots_known = true;
                if live || self.machines.others().next().is_none() {
                    self.bots_read = Some(Instant::now());
                }
                if let Some(read) = rows.ok().and_then(|mut rows| rows.pop()) {
                    self.keep_bots(read);
                }
            }
            Read::Plans(_) | Read::KeptPlans => {
                self.asked.remove(&read);
                match read {
                    Read::KeptPlans => self.kept_plans_read = Some(Instant::now()),
                    Read::Plans(u32::MAX) => {}
                    _ => self.plans_read = Some(Instant::now()),
                }
                self.plans_error = rows.as_ref().err().cloned();
                self.plans = rows.ok().or(self.plans.take());
            }
        }
    }

    fn keep_merges(&mut self, mut read: Value) {
        let mut rows: Vec<Value> = match read["rows"].take() {
            Value::Array(rows) => rows,
            _ => Vec::new(),
        };
        let mut repos = read["repos"].take();
        for (repo, now) in repos.as_object_mut().into_iter().flatten() {
            let was = &self.merge_queues[repo];
            if now["error"].is_string() && was["at"].is_u64() {
                (now["at"], now["cut"]) = (was["at"].clone(), was["cut"].clone());
                rows.extend(self.merges.extract_if(.., |r| r["repo"] == *repo));
            }
        }
        rows.sort_by(|a, b| str(a, "repo").cmp(str(b, "repo")));
        (self.merges, self.merge_queues) = (rows, repos);
    }

    fn keep_bots(&mut self, mut read: Value) {
        let mut rows: Vec<Value> = match read["rows"].take() {
            Value::Array(rows) => rows,
            _ => Vec::new(),
        };
        let unread = read["unread"].take();
        if unread[&self.machine].is_string() {
            let own = |b: &mut Value| b["machine"] == *self.machine;
            rows.splice(0..0, self.bots.extract_if(.., own));
        }
        let count = |of: fn(&&Value) -> bool| rows.iter().filter(of).count();
        let running = count(|b| b["running"].is_object());
        let failed = count(|b| b["runs"][0]["ok"] == false);
        let line = json!({ "group": "bots", "running": running, "failed": failed,
            "unread": unread, "at": now() });
        self.bots_line = Some(line);
        self.bots = rows;
    }

    pub fn news(&mut self) -> Option<&Result<String, String>> {
        self.toast
            .take_if(|t| t.1.elapsed() > Duration::from_secs(8));
        self.toast.as_ref().map(|t| &t.0)
    }
}
