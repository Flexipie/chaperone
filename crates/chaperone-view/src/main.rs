//! chaperone-view: a read-only window on every lane. The left side lists
//! the lanes by repo, the right side shows the picked one: its issue, what
//! it is doing now, what got decided and asked, and its timeline. It opens
//! the ledger read-only and redraws when the ledger changes.

mod lane;
mod list;
mod read;
mod theme;
mod words;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clap::Parser;
use eframe::egui;

use read::{Shared, Want};

/// Repaints with no ledger change, so ages move.
const AGE_TICK: Duration = Duration::from_secs(30);

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Path to the ledger (defaults to chaperone/ledger.db in the user data dir)
    #[arg(long)]
    db: Option<PathBuf>,
    /// Open on this lane
    #[arg(long)]
    lane: Option<i64>,
}

fn main() -> eframe::Result {
    let args = Args::parse();
    // The CLI's default too.
    let default = dirs::data_dir().map(|d| d.join("chaperone").join("ledger.db"));
    let Some(path) = args.db.or(default) else {
        eprintln!("no user data directory; pass --db");
        std::process::exit(2);
    };
    let shared = Arc::new(Mutex::new(Shared::default()));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 760.0]),
        ..eframe::NativeOptions::default()
    };
    eframe::run_native(
        "Chaperone lanes",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            read::spawn(path, shared.clone(), move || ctx.request_repaint());
            Ok(Box::new(App {
                shared,
                want: Want {
                    selected: args.lane,
                    done: false,
                },
                offset: local_offset(),
                issue_open: false,
                query: String::new(),
            }))
        }),
    )
}

struct App {
    shared: Arc<Mutex<Shared>>,
    want: Want,
    /// Local time minus UTC, in seconds.
    offset: i64,
    issue_open: bool,
    /// The search field: issue key, lane number or title.
    query: String,
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let now = read::now();
        let mut shared = self.shared.lock().unwrap();
        let picked = self.want.selected;
        let find =
            ui.input(|i| (i.modifiers.command || i.modifiers.ctrl) && i.key_pressed(egui::Key::F));
        egui::Panel::left("lanes")
            .resizable(true)
            .default_size(360.0)
            .frame(egui::Frame::new().fill(theme::GROUND).inner_margin(14))
            .show(ui, |ui| {
                // Hold the default width before the list fills it.
                ui.set_min_width(ui.available_width());
                let field = egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Find an issue, lane or title (Ctrl+F)")
                    .desired_width(f32::INFINITY)
                    .margin(egui::vec2(10.0, 8.0));
                let field = ui.add(field);
                if find {
                    field.request_focus();
                }
                if field.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    self.query.clear();
                }
                // Enter opens the first lane that matches.
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.checkbox(&mut self.want.done, "Show lanes done today");
                match &shared.snap {
                    Some(Ok(snap)) => {
                        if enter
                            && let Some(r) =
                                snap.rows.iter().find(|r| list::matches(r, &self.query))
                        {
                            self.want.selected = Some(r.id);
                        }
                        list::draw(ui, &snap.rows, &self.query, &mut self.want.selected, now)
                    }
                    Some(Err(_)) => {}
                    None => {
                        ui.label(egui::RichText::new("Reading the ledger...").color(theme::MUTED));
                    }
                }
            });
        if self.want.selected != picked {
            self.issue_open = false;
        }
        let frame = egui::Frame::new()
            .fill(theme::GROUND)
            .inner_margin(egui::Margin {
                left: 32,
                right: 24,
                top: 18,
                bottom: 0,
            });
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| match &shared.snap {
                Some(Err(e)) => {
                    let text =
                        format!("Can't read the ledger: {e}. Pass --db with the ledger's path.");
                    ui.label(egui::RichText::new(text).color(theme::CORAL));
                }
                Some(Ok(snap)) => match (&snap.detail, self.want.selected) {
                    // Drawn only for the lane it was read for.
                    (Some(d), Some(id)) if d.item.id == id => {
                        lane::draw(ui, d, now, self.offset, &mut self.issue_open)
                    }
                    (_, Some(_)) => {
                        ui.label(egui::RichText::new("Reading the lane...").color(theme::MUTED));
                    }
                    (_, None) => {
                        let text = "Pick a lane on the left to see what it is doing.";
                        ui.label(egui::RichText::new(text).color(theme::MUTED));
                    }
                },
                None => {}
            });
        shared.want = self.want;
        ui.ctx().request_repaint_after(AGE_TICK);
    }
}

/// Local time minus UTC in seconds, from `date +%z`; 0 when it cannot tell.
fn local_offset() -> i64 {
    let out = std::process::Command::new("date").arg("+%z").output();
    let z = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let Ok(z) = z else { return 0 };
    let sign = if z.starts_with('-') { -1 } else { 1 };
    let n = |r: std::ops::Range<usize>| z.get(r).and_then(|d| d.parse::<i64>().ok());
    match (n(1..3), n(3..5)) {
        (Some(h), Some(m)) => sign * (h * 3600 + m * 60),
        _ => 0,
    }
}
