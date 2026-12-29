//! `chaperone` with no command: the terminal UI (#490). It shows the rows
//! `inbox`, `lanes`, `lane`, `queue list`, `plans` and `bots list` print and calls the writes
//! `answer` and `merge` call, the queue's (#494) and the bots' (#735).

mod app;
mod data;
#[cfg(test)]
mod tests;
mod theme;
mod view;

use std::io::{Write, stdout};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use chaperone_core::ledger::Ledger;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, MouseEventKind,
};
use ratatui::crossterm::terminal::{EnterAlternateScreen, enable_raw_mode};
use ratatui::crossterm::{cursor, execute};
use serde_json::Value;

use crate::cli::ActorArgs;
use crate::machines::Machines;
use crate::output::{CliError, Outcome};
use app::App;
pub use data::{ASKS_FOR_WORK, age, lasted, orchestrator_agent, owner_asks, tell_orchestrator};
use data::{Binary, Job, Read, Snapshot, Want};

const SPINNER_TURN: Duration = Duration::from_millis(120);

enum Msg {
    /// The next one is read once the sender is dropped.
    Input(std::io::Result<Event>, Option<mpsc::Sender<()>>),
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
    app.daily = data::last_numbers(db);
    let (data, path, read) = (tx.clone(), db.to_path_buf(), machines.clone());
    thread::spawn(move || {
        data::follow(&ledger, &read, &path, &wanted, |d| {
            data.send(Msg::Data(Box::new(d))).is_ok()
        });
    });
    let agents = want.clone();
    thread::spawn(move || data::follow_agents(|a| agents.send(Want::Agents(a)).is_ok()));
    let (prs, path) = (want.clone(), db.to_path_buf());
    thread::spawn(move || data::follow_prs(&path, |p| prs.send(Want::Prs(p)).is_ok()));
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
            // What a key or click opens has the keyboard to itself.
            let acts = match &event {
                Ok(Event::Mouse(mouse)) => matches!(mouse.kind, MouseEventKind::Down(_)),
                event => event.is_ok(),
            };
            let (handled, wait) = mpsc::channel();
            let msg = Msg::Input(event, acts.then_some(handled));
            if input.send(msg).is_err() || last {
                break;
            }
            let _ = wait.recv();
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
    let binary = Binary::running();
    while !app.quit {
        app.frame = (start.elapsed().as_millis() / SPINNER_TURN.as_millis()) as usize;
        app.replaced = binary.as_ref().is_some_and(Binary::replaced);
        app.wants().into_iter().for_each(&read);
        terminal.draw(|f| view::draw(f, app))?;
        let idle = Duration::from_secs(if app.toast.is_some() { 1 } else { 10 });
        let mut next = match rx.recv_timeout(if app.moves() { SPINNER_TURN } else { idle }) {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        while let Some(msg) = next {
            let page = app.page_here();
            match msg {
                Msg::Input(event, _handled) => {
                    if let Some(job) = app.on(event?) {
                        let _ = jobs.send((!app.busy, job));
                    }
                    if let Some((machine, there)) = app.visit.take() {
                        visit(terminal, &machine, &there, || {
                            if let Ok(msg) = rx.recv_timeout(SPINNER_TURN) {
                                take(app, msg, want);
                            }
                        })?;
                    }
                }
                msg => take(app, msg, want),
            }
            if app.page_here() != page {
                let _ = want.send(Want::Page(app.page_here()));
            }
            next = rx.try_recv().ok();
        }
    }
    Ok(())
}

fn take(app: &mut App, msg: Msg, want: &mpsc::Sender<Want>) {
    match msg {
        Msg::Input(..) => {}
        Msg::Data(data) => app.load(*data),
        Msg::Machine(name) => app.host = name,
        Msg::Done { aside, result } => {
            app.done(aside, result);
            let _ = want.send(Want::Reread);
        }
        Msg::Found(read, rows) => app.found(read, rows),
    }
}

fn visit(
    terminal: &mut DefaultTerminal,
    machine: &str,
    there: &Command,
    mut meanwhile: impl FnMut(),
) -> std::io::Result<()> {
    execute!(stdout(), DisableMouseCapture, DisableBracketedPaste)?;
    ratatui::restore();
    execute!(stdout(), cursor::Show)?;
    println!("chaperone: opening {machine}");
    // Job control: ctrl-c reaches the terminal's own group, never this process.
    let apart = "set -m; trap : INT; \"$@\"; ended=$?; set +m; exit $ended";
    let mut shell = Command::new("sh");
    shell.args(["-c", apart, "sh"]);
    let mut child = shell
        .arg(there.get_program())
        .args(there.get_args())
        .spawn()?;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => meanwhile(),
        }
    };
    enable_raw_mode()?;
    if !status.success() {
        print!("chaperone: the terminal on {machine} ended ({status}). Enter goes back\r\n");
        while !matches!(event::read()?, Event::Key(_)) {}
    }
    let screen = (
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
    );
    execute!(stdout(), screen.0, screen.1, screen.2)?;
    terminal.clear()
}
