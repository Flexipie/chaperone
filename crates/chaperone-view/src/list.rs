//! The strip board: one strip per lane, grouped by repo, filtered by the
//! search field.

use eframe::egui::{self, CornerRadius, FontId, Rect, Sense, vec2};

use crate::read::Row;
use crate::theme::{self, INK, MUTED, STRIP, STRIP_ON};
use crate::words;

const PAD: f32 = 10.0;
const BAR: f32 = 4.0;

/// The row matches the search: its issue key, lane number or title holds
/// `query`, case ignored. An empty query matches all.
pub fn matches(row: &Row, query: &str) -> bool {
    let q = query.trim().trim_start_matches('#').to_lowercase();
    q.is_empty()
        || row.id.to_string().starts_with(&q)
        || row
            .key
            .as_deref()
            .is_some_and(|k| k.to_lowercase().contains(&q))
        || row.title.to_lowercase().contains(&q)
}

/// Draws the strips that match `query`; a click selects one.
pub fn draw(ui: &mut egui::Ui, rows: &[Row], query: &str, selected: &mut Option<i64>, now: i64) {
    let shown: Vec<&Row> = rows.iter().filter(|r| matches(r, query)).collect();
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut repo = None;
            for row in &shown {
                if repo != Some(&row.repo) {
                    repo = Some(&row.repo);
                    let n = shown.iter().filter(|r| r.repo == row.repo).count();
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(&row.repo).font(egui::FontId::proportional(13.0)),
                        );
                        ui.label(egui::RichText::new(n.to_string()).small().color(MUTED));
                    });
                    ui.add_space(2.0);
                }
                if strip(ui, row, *selected == Some(row.id), now).clicked() {
                    *selected = Some(row.id);
                }
            }
            if shown.is_empty() {
                ui.add_space(14.0);
                let text = if query.trim().is_empty() {
                    "No open lanes. Tick the box above to see those done today.".to_string()
                } else {
                    format!("No lane matches \"{}\".", query.trim())
                };
                ui.label(egui::RichText::new(text).color(MUTED));
            }
        });
}

/// One lane: its state bar, issue key and age, title, and state word.
fn strip(ui: &mut egui::Ui, row: &Row, on: bool, now: i64) -> egui::Response {
    let (word, color) = theme::state(&row.status, row.phase.as_deref(), row.flag);
    let width = ui.available_width();
    let inner = width - BAR - 2.0 * PAD;
    let p = ui.painter();
    let key = match &row.key {
        Some(k) => format!("{k}  #{}", row.id),
        None => format!("#{}", row.id),
    };
    let key = p.layout_no_wrap(key, egui::FontId::proportional(13.0), INK);
    let age = row.last.map(|t| words::ago(t, now)).unwrap_or_default();
    let age = p.layout_no_wrap(age, FontId::proportional(12.0), MUTED);
    let title = p.layout(row.title.clone(), FontId::proportional(14.0), INK, inner);
    let state = p.layout_no_wrap(word.into(), FontId::proportional(12.0), color);
    let h = PAD + key.size().y + 3.0 + title.size().y + 3.0 + state.size().y + PAD;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
    let fill = if on || resp.hovered() {
        STRIP_ON
    } else {
        STRIP
    };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(3), fill);
    let bar = Rect::from_min_size(rect.min, vec2(BAR, h));
    p.rect_filled(
        bar,
        CornerRadius {
            nw: 3,
            sw: 3,
            ne: 0,
            se: 0,
        },
        color,
    );
    let x = rect.min.x + BAR + PAD;
    let mut y = rect.min.y + PAD;
    p.galley(egui::pos2(x, y), key.clone(), INK);
    p.galley(egui::pos2(rect.max.x - PAD - age.size().x, y), age, MUTED);
    y += key.size().y + 3.0;
    p.galley(egui::pos2(x, y), title.clone(), INK);
    y += title.size().y + 3.0;
    p.galley(egui::pos2(x, y), state, color);
    if resp.has_focus() {
        p.rect_stroke(
            rect,
            CornerRadius::same(3),
            egui::Stroke::new(1.0, INK),
            egui::StrokeKind::Inside,
        );
    }
    ui.add_space(4.0);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_by_issue_lane_or_title() {
        let row = Row {
            id: 294,
            key: Some("CORE-5622".into()),
            title: "ops can read the owed-mint count".into(),
            repo: "o/r".into(),
            status: "active".into(),
            phase: None,
            last: None,
            flag: false,
        };
        for q in ["", "core-5622", "5622", "#294", "294", "OWED-MINT"] {
            assert!(matches(&row, q), "{q}");
        }
        for q in ["CORE-5623", "#29 4", "rider"] {
            assert!(!matches(&row, q), "{q}");
        }
    }
}
