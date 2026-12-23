//! What fed the input: totals and a 24-hour strip per day.

use eframe::egui::{self, pos2, Color32, Rect, RichText, Sense, Vec2};

use gear_ups::channel::{fill, Light};
use gear_ups::config::Config;
use gear_ups::events::duration_text;
use gear_ups::schedule::{hm, Day, Range, Schedule};
use gear_ups::snapshot::unix_now;
use gear_ups::supply::{totals, Period, Source};

use crate::backend::View;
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

fn ranges_text(ranges: &[Range]) -> String {
    let texts: Vec<String> = ranges
        .iter()
        .map(|&(a, b)| format!("{}–{}", hm(a), hm(b)))
        .collect();
    texts.join(",  ")
}

/// Planned cuts for today and tomorrow and what comes next.
fn plan_card(ui: &mut egui::Ui, schedule: &Schedule, group: &str, now: u64) {
    if group.is_empty() {
        return;
    }
    theme::card(
        ui,
        &format!("ГРАФІК ВІДКЛЮЧЕНЬ · ГРУПА {group}"),
        |ui| {
            let local = now as i64 + utc_offset_secs(now);
            let (today, minute) = (local.div_euclid(DAY), (local.rem_euclid(DAY) / 60) as u32);
            // Days saved for the previous group do not count.
            let known = |day: i64| schedule.days.get(&day).filter(|d| d.group == group);
            let next = known(today).and_then(|_| schedule.at(today, minute));
            if let Some((off, change)) = next {
                let when = change.map(|m| {
                    let left = duration_text((m - minute) as i64 * 60);
                    let day = if m > 1440 { "завтра о " } else { "о " };
                    format!("{day}{} (через {left})", hm(m))
                });
                let text = match (off, when) {
                    (true, Some(w)) => format!("За графіком світла зараз немає, увімкнуть {w}"),
                    (true, None) => "За графіком світла зараз немає до кінця доби".into(),
                    (false, Some(w)) => format!("За графіком світло є, вимкнуть {w}"),
                    (false, None) => "За графіком світло є, вимкнень попереду немає".into(),
                };
                let color = if off { Level::Warn } else { Level::Ok }.color();
                theme::lamp(ui, &text, true, color);
            }
            egui::Grid::new("plan").spacing([24.0, 4.0]).show(ui, |ui| {
                for (label, day) in [("Сьогодні", today), ("Завтра", today + 1)] {
                    ui.label(label);
                    match known(day) {
                        None => ui.label(RichText::new("графіка ще немає").color(theme::WEAK)),
                        Some(d) if d.off.is_empty() && d.maybe.is_empty() => {
                            ui.label("без відключень")
                        }
                        Some(d) => {
                            let mut text = ranges_text(&d.off);
                            if !d.maybe.is_empty() {
                                let gap = if text.is_empty() { "" } else { ";  " };
                                text += &format!("{gap}можливо {}", ranges_text(&d.maybe));
                            }
                            ui.label(RichText::new(text).strong())
                        }
                    };
                    ui.end_row();
                }
            });
            if !schedule.updated.is_empty() {
                let note = format!("Дані ДТЕК від {}", schedule.updated);
                ui.label(RichText::new(note).size(12.0).color(theme::WEAK));
            }
        },
    );
}

/// The whole tab.
pub fn tab(ui: &mut egui::Ui, view: &View, cfg: &Config) {
    let now = unix_now();
    plan_card(ui, &view.schedule, &cfg.outage_group, now);
    let lights: &[Light] = if cfg.outage_channel.is_empty() {
        &[]
    } else {
        &view.lights
    };
    if let Ok(history) = view.history.lock() {
        card(ui, &history.supply, lights, &view.schedule, now);
    }
}

fn light_color(on: bool) -> Color32 {
    if on {
        Color32::from_rgb(178, 223, 188)
    } else {
        Color32::from_rgb(255, 217, 153)
    }
}

fn light_name(on: bool) -> &'static str {
    if on {
        "Світло було (канал)"
    } else {
        "Світла не було (канал)"
    }
}

/// Seconds with and without power according to the channel.
fn light_totals(lights: &[Light], from: u64, to: u64) -> (u64, u64) {
    let sum = |on: bool| {
        lights
            .iter()
            .filter(|l| l.on == on)
            .map(|l| l.to.min(to).saturating_sub(l.from.max(from)))
            .sum()
    };
    (sum(true), sum(false))
}

fn card(ui: &mut egui::Ui, periods: &[Period], lights: &[Light], schedule: &Schedule, now: u64) {
    theme::card(ui, "ЧИ БУЛО СВІТЛО", |ui| {
        let offset = utc_offset_secs(now);
        let today = (now as i64 + offset).div_euclid(DAY);
        let start = |day: i64| (day * DAY - offset).max(0) as u64;
        let filled = fill(periods, lights, start(today - 29), now);
        let first = periods.first().map(|p| p.from);
        let first = first
            .into_iter()
            .chain(filled.first().map(|l| l.from))
            .min();
        let Some(first) = first else {
            ui.label(RichText::new("Даних ще немає.").color(theme::WEAK));
            return;
        };

        egui::Grid::new("supply_totals")
            .spacing([24.0, 4.0])
            .show(ui, |ui| {
                let weak = |ui: &mut egui::Ui, text: &str| {
                    ui.label(RichText::new(text).color(theme::WEAK));
                };
                ui.label("");
                ui.label("Світло було");
                ui.label("Без світла");
                weak(ui, "ПК від інвертора");
                weak(ui, "ПК від батареї ДБЖ");
                weak(ui, "Невідомо");
                ui.end_row();
                for (label, days) in [("Сьогодні", 1), ("7 днів", 7), ("30 днів", 30)]
                {
                    let from = start(today - days + 1).max(first);
                    let [mains, inverter, battery] = totals(periods, from, now);
                    let (on, off) = light_totals(&filled, from, now);
                    let (with, without) = (mains + on, inverter + battery + off);
                    let unknown = now.saturating_sub(from + with + without);
                    ui.label(label);
                    for secs in [with, without] {
                        ui.label(RichText::new(duration_text(secs as i64)).strong());
                    }
                    for secs in [inverter, battery, unknown] {
                        weak(ui, &duration_text(secs as i64));
                    }
                    ui.end_row();
                }
            });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            for s in Source::ALL {
                theme::lamp(ui, name(s), true, color(s));
            }
            if !lights.is_empty() {
                for on in [true, false] {
                    theme::lamp(ui, light_name(on), true, light_color(on));
                }
            }
        });
        ui.add_space(4.0);

        let first_day = (first as i64 + offset).div_euclid(DAY);
        for day in (first_day.max(today - DAYS + 1)..=today).rev() {
            let (from, to) = (start(day), start(day + 1));
            let (_, m, d) = civil_from_days(day);
            let [_, inverter, battery] = totals(periods, from, to);
            let out = inverter + battery + light_totals(&filled, from, to).1;
            ui.horizontal(|ui| {
                let label = format!("{} {d:02}.{m:02}", WEEKDAYS[weekday(day)]);
                ui.add_sized(
                    [64.0, 16.0],
                    egui::Label::new(RichText::new(label).monospace().color(theme::WEAK)),
                );
                let width = (ui.available_width() - 190.0).max(120.0);
                let plan = schedule.days.get(&day);
                strip(ui, periods, &filled, plan, (from, to), offset, width);
                ui.label(if out == 0 {
                    RichText::new("світло було").color(theme::WEAK)
                } else {
                    RichText::new(format!("без світла {}", duration_text(out as i64)))
                });
            });
        }
        ui.label(
            RichText::new(
                "Смуга — доба від 00:00 до 24:00. Бліде — за даними каналу, коли ПК був вимкнений; канал може помилятися. Сіре — невідомо. Темна риска знизу — відключення за графіком.",
            )
            .size(12.0)
            .color(theme::WEAK),
        );
    });
}

fn strip(
    ui: &mut egui::Ui,
    periods: &[Period],
    lights: &[Light],
    plan: Option<&Day>,
    (from, to): (u64, u64),
    offset: i64,
    width: f32,
) {
    let (all, response) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::hover());
    let rect = Rect::from_min_size(all.min, Vec2::new(width, 16.0));
    let p = ui.painter();
    if let Some(d) = plan {
        let slate = Color32::from_rgb(51, 65, 85);
        let lines = [(&d.off, slate), (&d.maybe, slate.gamma_multiply(0.4))];
        for (ranges, color) in lines {
            for &(a, b) in ranges {
                let x = |m: u32| all.left() + m as f32 / 1440.0 * all.width();
                let bar =
                    Rect::from_min_max(pos2(x(a), all.bottom() - 4.0), pos2(x(b), all.bottom()));
                p.rect_filled(bar, 0.0, color);
            }
        }
    }
    p.rect_filled(rect, 3.0, theme::BORDER);
    let x = |t: u64| {
        let share = t.saturating_sub(from) as f32 / (to - from) as f32;
        rect.left() + share.min(1.0) * rect.width()
    };
    let lights = || lights.iter().filter(|l| l.to > from && l.from < to);
    for l in lights() {
        let bar = Rect::from_min_max(pos2(x(l.from), rect.top()), pos2(x(l.to), rect.bottom()));
        p.rect_filled(bar, 0.0, light_color(l.on));
    }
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
        let line = |name: &str, from: u64, to: u64| {
            let local = |t: u64| date_time((t as i64 + offset) as f64);
            let lasted = duration_text((to - from) as i64);
            format!("{name}: {} – {} ({lasted})", local(from), local(to))
        };
        let mut lines = Vec::new();
        if let Some(q) = hit {
            lines.push(line(name(q.source), q.from, q.to));
        } else if let Some(l) = lights().find(|l| x(l.from) <= pos.x && pos.x <= x(l.to)) {
            lines.push(line(light_name(l.on), l.from, l.to));
        }
        if let Some(d) = plan.filter(|d| !d.off.is_empty()) {
            let (group, off) = (&d.group, ranges_text(&d.off));
            lines.push(format!("Графік групи {group}: {off}"));
        }
        if !lines.is_empty() {
            response.on_hover_text(lines.join("\n"));
        }
    }
}
