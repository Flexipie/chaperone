//! The selected lane, in one reading column: who and where, what waits on
//! you, what it is doing now, its issue, what got decided, its timeline.

use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, RichText, Sense, vec2};

use crate::read::Detail;
use crate::theme::{self, AMBER, CORAL, INK, MUTED, SAGE};
use crate::words::{self, Line};

/// Issue lines shown before "Show the whole issue".
const ISSUE_LINES: usize = 8;
const NOW_CHECKS: usize = 3;
const TIME_COL: f32 = 40.0;

pub fn draw(ui: &mut egui::Ui, d: &Detail, now: i64, offset: i64, issue_open: &mut bool) {
    let it = &d.item;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_max_width(theme::MEASURE);
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let key = it
                    .source_id
                    .clone()
                    .unwrap_or_else(|| format!("#{}", it.id));
                ui.label(RichText::new(key).font(egui::FontId::proportional(14.0)));
                ui.label(RichText::new(format!("lane #{}", it.id)).color(MUTED));
                if let Some(pr) = &it.pr_ref {
                    match pr_url(pr) {
                        Some(url) => ui.hyperlink_to(pr, url),
                        None => ui.label(pr),
                    };
                } else if let Some(repo) = &it.repo_slug {
                    ui.label(RichText::new(repo).color(MUTED));
                }
            });
            ui.add_space(4.0);
            let title = RichText::new(&it.title)
                .font(egui::FontId::proportional(26.0))
                .color(INK);
            ui.add(egui::Label::new(title).wrap());
            ui.add_space(4.0);
            let flag = d.asks.iter().any(|(_, a)| a.is_none());
            let (word, color) = theme::state(&it.status, it.phase.as_deref(), flag);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(word).color(color));
                let holder = match &it.agent {
                    Some(a) => format!("{a} holds it, lease {}", it.lease_state),
                    None => "Nobody holds it".into(),
                };
                ui.label(RichText::new(holder).color(MUTED));
            });
            if let Some(branch) = &it.branch {
                ui.label(RichText::new(branch).small().color(MUTED));
            }

            for (q, _) in d.asks.iter().filter(|(_, a)| a.is_none()) {
                ui.add_space(12.0);
                Frame::new()
                    .fill(AMBER.gamma_multiply(0.14))
                    .corner_radius(CornerRadius::same(3))
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let head =
                            RichText::new("Waiting on you").font(egui::FontId::proportional(14.0));
                        ui.label(head.color(AMBER));
                        ui.label(q);
                    });
            }

            section(ui, "Doing now");
            if let Some(h) = &d.handoff {
                ui.label(&h.summary);
            }
            let next = d.handoff.as_ref().and_then(|h| h.next_action.as_ref());
            if let Some(next) = it.next_action.as_ref().or(next) {
                ui.label(RichText::new(format!("Next: {next}")).color(MUTED));
            }
            if let Some(blocker) = &it.blocker {
                ui.label(RichText::new(format!("Blocked: {blocker}")).color(CORAL));
            }
            if let Some((ready, why)) = &d.ready {
                let text = if *ready {
                    format!("Ready to merge: {why}")
                } else {
                    format!("Not ready: {why}")
                };
                ui.label(RichText::new(text).color(MUTED));
            }
            if let Some(g) = &d.gates {
                let passed = g.gates.iter().filter(|r| r.passed).count();
                let open: Vec<String> = g
                    .gates
                    .iter()
                    .filter(|r| !r.passed)
                    .map(|r| r.gate.replace('_', " "))
                    .collect();
                let mut text = format!("{passed} of {} gates pass.", g.gates.len());
                if !open.is_empty() {
                    text += &format!(" Still open: {}.", open.join(", "));
                }
                ui.label(RichText::new(text).color(MUTED));
            }
            ui.add_space(4.0);
            for line in d.lines.iter().filter(|l| l.check).take(NOW_CHECKS) {
                line_row(ui, line, now, offset);
            }

            section(ui, "Issue");
            match &d.issue {
                Some((title, body)) => {
                    let t =
                        RichText::new(words::unlink(title)).font(egui::FontId::proportional(18.0));
                    ui.add(egui::Label::new(t).wrap());
                    let lines: Vec<&str> = body.lines().collect();
                    let cut = !*issue_open && lines.len() > ISSUE_LINES;
                    let shown = if cut {
                        &lines[..ISSUE_LINES]
                    } else {
                        &lines[..]
                    };
                    let b = RichText::new(words::unlink(&shown.join("\n")))
                        .font(egui::FontId::proportional(15.0));
                    ui.add(egui::Label::new(b).wrap());
                    if lines.len() > ISSUE_LINES {
                        let more = if cut {
                            "Show the whole issue"
                        } else {
                            "Show less"
                        };
                        if ui.link(more).clicked() {
                            *issue_open = !*issue_open;
                        }
                    }
                }
                None => {
                    let t = "The lane was claimed without the issue's text.";
                    ui.label(RichText::new(t).color(MUTED));
                }
            }

            section(ui, "Decisions and questions");
            let mut any = false;
            for text in &d.decisions {
                ui.add(egui::Label::new(text.as_str()).wrap());
                ui.add_space(2.0);
                any = true;
            }
            for (q, a) in &d.asks {
                ui.label(format!("Asked {q}"));
                match a {
                    Some(a) => ui.label(RichText::new(format!("Answered {a}")).color(MUTED)),
                    None => ui.label(RichText::new("No answer yet").color(AMBER)),
                };
                ui.add_space(2.0);
                any = true;
            }
            for f in &d.plan_findings {
                ui.label(format!("Plan finding: {}", f.title));
                let state = match &f.reason {
                    Some(r) => format!("{}: {r}", f.status),
                    None => f.status.clone(),
                };
                ui.label(RichText::new(state).color(MUTED));
                ui.add_space(2.0);
                any = true;
            }
            if !any {
                ui.label(RichText::new("Nothing decided or asked on this lane yet.").color(MUTED));
            }

            section(ui, "Timeline");
            for line in &d.lines {
                line_row(ui, line, now, offset);
            }
            ui.add_space(24.0);
        });
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(22.0);
    ui.label(RichText::new(title).font(egui::FontId::proportional(16.0)));
    ui.add_space(2.0);
}

/// A time column, a dot for a check's result, and the line.
fn line_row(ui: &mut egui::Ui, line: &Line, now: i64, offset: i64) {
    ui.horizontal_top(|ui| {
        let at = words::clock(&line.at, now, offset);
        ui.allocate_ui_with_layout(
            vec2(TIME_COL, 18.0),
            Layout::right_to_left(Align::Min),
            |ui| ui.label(RichText::new(at).small().color(MUTED)),
        );
        let (dot, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
        let color: Option<Color32> = line.pass.map(|p| if p { SAGE } else { CORAL });
        if let Some(c) = color {
            ui.painter().circle_filled(dot.center(), 3.5, c);
        }
        let text = RichText::new(&line.text);
        let text = if line.pass == Some(false) {
            text.color(CORAL)
        } else {
            text
        };
        ui.add(egui::Label::new(text).wrap());
    });
}

/// `owner/repo#12` as its GitHub pull request page.
fn pr_url(pr: &str) -> Option<String> {
    let (repo, n) = pr.split_once('#')?;
    n.parse::<u64>().ok()?;
    repo.contains('/')
        .then(|| format!("https://github.com/{repo}/pull/{n}"))
}
