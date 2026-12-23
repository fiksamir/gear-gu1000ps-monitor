//! What fed the input: totals and a 24-hour strip per day.

use eframe::egui::{self, pos2, Color32, Rect, RichText, Sense, Vec2};

use gear_ups::events::duration_text;
use gear_ups::supply::{totals, Period, Source};

use crate::chart::{civil_from_days, date_time, utc_offset_secs, weekday, WEEKDAYS};
use crate::theme;
use crate::tray::Level;

const DAY: i64 = 86_400;
/// Days shown as strips.
const DAYS: i64 = 14;

fn color(s: Source) -> Color32 {
    match s {
        Source::Mains => Level::Ok.color(),
        Source::Inverter => Color32::from_rgb(255, 160, 0),
        Source::Battery => Level::Alarm.color(),
    }
}

fn name(s: Source) -> &'static str {
    match s {
        Source::Mains => "Мережа",
        Source::Inverter => "Інвертор",
        Source::Battery => "Батарея ДБЖ",
    }
}

pub fn card(ui: &mut egui::Ui, periods: &[Period], now: u64) {
    theme::card(ui, "ЖИВЛЕННЯ", |ui| {
        let Some(first) = periods.first().map(|p| p.from) else {
            ui.label(RichText::new("Даних ще немає.").color(theme::WEAK));
            return;
        };
        let offset = utc_offset_secs(now);
        let today = (now as i64 + offset).div_euclid(DAY);
        let start = |day: i64| (day * DAY - offset).max(0) as u64;

        egui::Grid::new("supply_totals")
            .spacing([24.0, 4.0])
            .show(ui, |ui| {
                ui.label("");
                for s in Source::ALL {
                    theme::lamp(ui, name(s), true, color(s));
                }
                ui.label(RichText::new("Без даних").color(theme::WEAK));
                ui.end_row();
                for (label, days) in [("Сьогодні", 1), ("7 днів", 7), ("30 днів", 30)]
                {
                    let from = start(today - days + 1).max(first);
                    let sums = totals(periods, from, now);
                    ui.label(label);
                    for secs in sums {
                        ui.label(RichText::new(duration_text(secs as i64)).strong());
                    }
                    let unknown = now.saturating_sub(from + sums.iter().sum::<u64>());
                    ui.label(RichText::new(duration_text(unknown as i64)).color(theme::WEAK));
                    ui.end_row();
                }
            });
        ui.add_space(6.0);

        let first_day = (first as i64 + offset).div_euclid(DAY);
        for day in (first_day.max(today - DAYS + 1)..=today).rev() {
            let (from, to) = (start(day), start(day + 1));
            let (_, m, d) = civil_from_days(day);
            let [_, inverter, battery] = totals(periods, from, to);
            ui.horizontal(|ui| {
                let label = format!("{} {d:02}.{m:02}", WEEKDAYS[weekday(day)]);
                ui.add_sized(
                    [64.0, 16.0],
                    egui::Label::new(RichText::new(label).monospace().color(theme::WEAK)),
                );
                let width = (ui.available_width() - 190.0).max(120.0);
                strip(ui, periods, from, to, offset, width);
                let out = inverter + battery;
                ui.label(if out == 0 {
                    RichText::new("світло було").color(theme::WEAK)
                } else {
                    RichText::new(format!("без світла {}", duration_text(out as i64)))
                });
            });
        }
        ui.label(
            RichText::new(
                "Смуга — доба від 00:00 до 24:00. Сіре — ПК або служба не працювали, тож що було зі світлом, невідомо.",
            )
            .size(12.0)
            .color(theme::WEAK),
        );
    });
}

fn strip(ui: &mut egui::Ui, periods: &[Period], from: u64, to: u64, offset: i64, width: f32) {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 16.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, theme::BORDER);
    let x = |t: u64| {
        let share = t.saturating_sub(from) as f32 / (to - from) as f32;
        rect.left() + share.min(1.0) * rect.width()
    };
    let shown = || periods.iter().filter(|p| p.to > from && p.from < to);
    // Short battery periods last, at least a pixel wide, so they stay visible.
    for source in Source::ALL {
        for q in shown().filter(|q| q.source == source) {
            let (a, b) = (x(q.from), x(q.to));
            let bar = Rect::from_min_max(
                pos2(a, rect.top()),
                pos2(b.max(a + 1.0).min(rect.right()), rect.bottom()),
            );
            p.rect_filled(bar, 0.0, color(source));
        }
    }
    for hour in [6.0, 12.0, 18.0] {
        let x = rect.left() + rect.width() * hour / 24.0;
        p.vline(x, rect.y_range(), (1.0, Color32::from_white_alpha(150)));
    }
    if let Some(pos) = response.hover_pos() {
        // Within two pixels, the shortest period wins: outages are thin.
        let hit = shown()
            .filter(|q| x(q.from) - 2.0 <= pos.x && pos.x <= x(q.to) + 2.0)
            .min_by_key(|q| q.to - q.from);
        if let Some(q) = hit {
            let local = |t: u64| date_time((t as i64 + offset) as f64);
            response.on_hover_text(format!(
                "{}: {} – {} ({})",
                name(q.source),
                local(q.from),
                local(q.to),
                duration_text((q.to - q.from) as i64)
            ));
        }
    }
}
