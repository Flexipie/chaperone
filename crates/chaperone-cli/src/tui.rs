//! `chaperone` with no command: the terminal UI (#490). It shows the rows
//! `inbox`, `lanes`, `lane`, `queue list` and `plans` print and calls the writes `answer` and
//! `merge` call, and the queue's (#494).

mod app;
mod data;
#[cfg(test)]
mod tests;
mod theme;
mod view;

use std::io::{Write, stdout};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use chaperone_core::ledger::Ledger;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event,
};
use ratatui::crossterm::execute;
use serde_json::Value;

use crate::cli::ActorArgs;
use crate::machines::Machines;
use crate::output::{CliError, Outcome};
use app::App;
pub use data::tell_orchestrator;
use data::{Job, Read, Snapshot, Want};

const SPINNER_TURN: Duration = Duration::from_millis(120);

enum Msg {
    Input(std::io::Result<Event>),
    Data(Box<Result<Snapshot, String>>),
    Machine(String),
    Done {
        aside: bool,
        result: Result<String, String>,
    },
    Found(Read, Result<Vec<Value>, String>),
}

pub fn run(db: &Path, read_only: bool) -> Result<Outcome, CliError> {
    let ledger = Ledger::open(db)?;
    let machines = Arc::new(Machines::load(db)?);
    let failed = |e: std::io::Error| CliError::Internal(format!("terminal: {e}"));
    let mut terminal = ratatui::try_init().map_err(failed)?;
    let restore = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
        restore(panic);
    }));
    let shown = show(&mut terminal, ledger, machines, db, read_only);
    let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    finish(shown.map_err(failed)?);
    Ok(Outcome::Written)
}

fn show(
    terminal: &mut DefaultTerminal,
    ledger: Ledger,
    machines: Arc<Machines>,
    db: &Path,
    read_only: bool,
) -> std::io::Result<Left> {
    execute!(stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    stdout().write_all(theme::ASK_BACKGROUND)?;
    stdout().flush()?;
    let (tx, rx) = mpsc::channel();
    let (want, wanted) = mpsc::channel();
    let mut app = App::of(&machines.machine);
    app.machines = machines.clone();
    let (data, path, read) = (tx.clone(), db.to_path_buf(), machines.clone());
    thread::spawn(move || {
        data::follow(&ledger, &read, &path, &wanted, |d| {
            data.send(Msg::Data(Box::new(d))).is_ok()
        });
    });
    let agents = want.clone();
    thread::spawn(move || data::follow_agents(|a| agents.send(Want::Agents(a)).is_ok()));
    if !read_only {
        let db = db.to_path_buf();
        thread::spawn(move || data::keep_swept(&db));
    }
    let machine = tx.clone();
    thread::spawn(move || machine.send(Msg::Machine(data::machine())));
    let input = tx.clone();
    thread::spawn(move || {
        loop {
            let event = event::read();
            let last = event.is_err();
            if input.send(Msg::Input(event)).is_err() || last {
                break;
            }
        }
    });
    let (jobs, todo) = mpsc::channel::<(bool, Job)>();
    let (said, path) = (tx.clone(), db.to_path_buf());
    let writes = thread::spawn(move || {
        for (aside, job) in todo {
            let result = job.run(&path, &ActorArgs::default(), read_only);
            if said.send(Msg::Done { aside, result }).is_err() {
                break;
            }
        }
    });
    let read = |read: Read| {
        let (tx, db, machines) = (tx.clone(), db.to_path_buf(), machines.clone());
        thread::spawn(move || {
            let rows = read.run(&db, &machines);
            tx.send(Msg::Found(read, rows))
        });
    };
    thread::spawn({
        let machines = machines.clone();
        move || data::follow_machines(&machines)
    });
    drive(terminal, &mut app, &rx, &want, &jobs, read)?;
    Ok(Left {
        count: app.writing.len(),
        writes,
        rx,
    })
}

/// The writes under way when the screen closed.
struct Left {
    count: usize,
    writes: thread::JoinHandle<()>,
    rx: Receiver<Msg>,
}

fn finish(left: Left) {
    if left.count == 0 {
        return;
    }
    eprintln!("chaperone: finishing {} write(s), ctrl-c stops", left.count);
    let _ = left.writes.join();
    for msg in left.rx.try_iter() {
        if let Msg::Done { result, .. } = msg {
            eprintln!("chaperone: {}", result.unwrap_or_else(|why| why));
        }
    }
}

fn drive(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    rx: &Receiver<Msg>,
    want: &mpsc::Sender<Want>,
    jobs: &mpsc::Sender<(bool, Job)>,
    read: impl Fn(Read),
) -> std::io::Result<()> {
    let start = Instant::now();
    while !app.quit {
        app.frame = (start.elapsed().as_millis() / SPINNER_TURN.as_millis()) as usize;
        app.wants().into_iter().for_each(&read);
        terminal.draw(|f| view::draw(f, app))?;
        let idle = Duration::from_secs(if app.toast.is_some() { 1 } else { 10 });
        let mut next = match rx.recv_timeout(if app.moves() { SPINNER_TURN } else { idle }) {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        while let Some(msg) = next {
            let page = app.page;
            match msg {
                Msg::Input(event) => {
                    if let Some(job) = app.on(event?) {
                        let _ = jobs.send((!app.busy, job));
                    }
                }
                Msg::Data(data) => app.load(*data),
                Msg::Machine(name) => app.host = name,
                Msg::Done { aside, result } => {
                    app.done(aside, result);
                    let _ = want.send(Want::Reread);
                }
                Msg::Found(read, rows) => app.found(read, rows),
            }
            if app.page != page {
                let _ = want.send(Want::Page(app.page));
            }
            next = rx.try_recv().ok();
        }
    }
    Ok(())
}
