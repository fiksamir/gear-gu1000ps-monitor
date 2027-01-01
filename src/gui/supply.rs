//! What fed the input: totals and a 24-hour strip per day.

use eframe::egui::{self, pos2, Color32, Rect, RichText, Sense, Vec2};

use gear_ups::channel::{fill, Light};
use gear_ups::config::Config;
use gear_ups::events::{duration_text, parse_time};
use gear_ups::history::GAP_SECS;
use gear_ups::reserve::Reserve;
use gear_ups::schedule::{hm, Day, Range, Schedule};
use gear_ups::snapshot::unix_now;
use gear_ups::supply::{totals, Period, Source};

use crate::backend::View;
use crate::chart::{civil_from_days, date_time, utc_offset_secs, weekday, WEEKDAYS};
use crate::inverter::charge_color;
use crate::theme;
use crate::tray::Level;

const DAY: i64 = 86_400;
/// Days shown as strips.
const DAYS_SHORT: i64 = 7;
const DAYS_LONG: i64 = 30;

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

/// Half an hour of the plan.
#[derive(Clone, Copy, PartialEq)]
enum Cell {
    On,
    Off,
    Maybe,
}

impl Cell {
    fn at(day: &Day, minute: u32) -> Cell {
        let within = |ranges: &[Range]| ranges.iter().any(|r| (r.0..r.1).contains(&minute));
        if within(&day.off) {
            Cell::Off
        } else if within(&day.maybe) {
            Cell::Maybe
        } else {
            Cell::On
        }
    }

    fn fill(self) -> Color32 {
        match self {
            Cell::On => Color32::WHITE,
            Cell::Off => Color32::from_rgb(209, 211, 214),
            Cell::Maybe => Color32::from_rgb(236, 237, 239),
        }
    }

    fn bolt(self) -> Color32 {
        match self {
            Cell::On => Color32::from_rgb(240, 180, 20),
            Cell::Off => Color32::from_rgb(20, 20, 24),
            Cell::Maybe => Color32::from_rgb(140, 144, 150),
        }
    }
}

/// One hour as DTEK draws it: grey with a crossed-out bolt where there is no
/// power; the half with power, if any, is white with its part of the bolt
/// in yellow.
fn hour_cell(p: &egui::Painter, rect: Rect, first: Cell, second: Cell) {
    let c = rect.center();
    let halves = [
        (Rect::from_min_max(rect.min, pos2(c.x, rect.max.y)), first),
        (Rect::from_min_max(pos2(c.x, rect.min.y), rect.max), second),
    ];
    for (half, cell) in halves {
        p.rect_filled(half, 0.0, cell.fill());
    }
    if first == Cell::On && second == Cell::On {
        return;
    }
    let r = (rect.width().min(rect.height()) * 0.34).min(9.0);
    let at = |x: f32, y: f32| pos2(c.x + x * r, c.y + y * r);
    for (half, cell) in halves {
        let p = p.with_clip_rect(half.intersect(p.clip_rect()));
        for part in [
            [at(0.35, -1.0), at(0.15, 0.2), at(-0.65, 0.2)],
            [at(-0.35, 1.0), at(-0.15, -0.2), at(0.65, -0.2)],
        ] {
            p.add(egui::Shape::convex_polygon(
                part.to_vec(),
                cell.bolt(),
                egui::Stroke::NONE,
            ));
        }
        // The slash, set off from the bolt by a gap.
        let slash = [at(-0.9, -0.85), at(0.9, 0.85)];
        p.line_segment(slash, (3.5, cell.fill()));
        p.line_segment(slash, (1.5, cell.bolt()));
    }
}

/// The plan as DTEK's table: a column per hour, a row per day.
fn plan_table(ui: &mut egui::Ui, rows: &[(&str, i64, Option<&Day>)], minute: u32) {
    const HEAD: f32 = 24.0;
    const ROW: f32 = 34.0;
    let width = ui.available_width();
    let label_width = if width < 700.0 { 108.0 } else { 120.0 };
    let height = HEAD + ROW * rows.len() as f32;
    let (all, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let p = ui.painter();
    let left = all.left() + label_width;
    let hour = (all.right() - left) / 24.0;
    let line = egui::Stroke::new(1.0, theme::BORDER);
    let head = Rect::from_min_size(all.min, Vec2::new(width, HEAD));
    p.rect_filled(head, 0.0, theme::FIELD);
    for h in 0..24 {
        // "00-01" where it fits.
        let text = if hour >= 34.0 {
            format!("{h:02}-{:02}", h + 1)
        } else {
            format!("{h:02}")
        };
        p.text(
            pos2(left + (h as f32 + 0.5) * hour, head.center().y),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(11.0),
            theme::TEXT,
        );
    }
    for (i, (label, day, plan)) in rows.iter().enumerate() {
        let row = Rect::from_min_size(
            pos2(all.left(), head.bottom() + ROW * i as f32),
            Vec2::new(width, ROW),
        );
        let (_, m, d) = civil_from_days(*day);
        p.text(
            pos2(row.left() + 8.0, row.center().y),
            egui::Align2::LEFT_CENTER,
            format!("{label}, {d:02}.{m:02}"),
            egui::FontId::proportional(13.5),
            theme::TEXT,
        );
        let cells = Rect::from_min_max(pos2(left, row.top()), row.max);
        if let Some(plan) = plan {
            for h in 0..24 {
                let cell = Rect::from_min_size(
                    pos2(left + h as f32 * hour, row.top()),
                    Vec2::new(hour, ROW),
                );
                let at = |m: u32| Cell::at(plan, h * 60 + m);
                hour_cell(p, cell, at(0), at(30));
            }
        } else {
            p.text(
                cells.center(),
                egui::Align2::CENTER_CENTER,
                "графіка ще немає",
                egui::FontId::proportional(13.5),
                theme::WEAK,
            );
        }
        p.hline(all.x_range(), row.top(), line);
        if plan.is_some() {
            for h in 0..24 {
                p.vline(left + h as f32 * hour, row.y_range(), line);
            }
        }
        if let (Some(plan), Some(pos)) = (plan, response.hover_pos()) {
            if row.contains(pos) {
                let mut text = match plan.off.is_empty() {
                    true => "Без відключень".to_string(),
                    false => format!("Без світла: {}", ranges_text(&plan.off)),
                };
                if !plan.maybe.is_empty() {
                    text += &format!("\nМожливо: {}", ranges_text(&plan.maybe));
                }
                response.clone().on_hover_text(text);
            }
        }
    }
    p.rect_stroke(all, 2.0, line, egui::StrokeKind::Inside);
    // Now, in the row of today.
    let x = left + minute as f32 / 60.0 * hour;
    let today = egui::Rangef::new(head.bottom(), head.bottom() + ROW);
    p.vline(x, today, (2.0, Level::Alarm.color()));
}

/// Whether the plan has the power off now, and when that changes, as text.
pub fn outlook(schedule: &Schedule, group: &str, now: u64) -> Option<(bool, Option<String>)> {
    let local = now as i64 + utc_offset_secs(now);
    let (today, minute) = (local.div_euclid(DAY), (local.rem_euclid(DAY) / 60) as u32);
    schedule.days.get(&today).filter(|d| d.group == group)?;
    let (off, change) = schedule.at(today, minute)?;
    let when = change.map(|m| {
        let left = duration_text((m - minute) as i64 * 60);
        let day = if m >= 1440 { "завтра о " } else { "о " };
        format!("{day}{} (через {left})", hm(m % 1440))
    });
    Some((off, when))
}

fn outlook_lamp(ui: &mut egui::Ui, schedule: &Schedule, group: &str, now: u64) {
    let Some((off, when)) = outlook(schedule, group, now) else {
        return;
    };
    let text = match (off, when) {
        (true, Some(w)) => format!("За графіком світла зараз немає, увімкнуть {w}"),
        (true, None) => "За графіком світла зараз немає до кінця доби".into(),
        (false, Some(w)) => format!("За графіком світло є, вимкнуть {w}"),
        (false, None) => "За графіком світло є, вимкнень попереду немає".into(),
    };
    let color = if off { Level::Warn } else { Level::Ok }.color();
    theme::lamp(ui, &text, true, color);
}

/// The short version for the main tab; true when the user wants the rest.
pub fn status_card(ui: &mut egui::Ui, view: &View, cfg: &Config, reserve: Option<Reserve>) -> bool {
    let now = unix_now();
    let group = &cfg.outage_group;
    theme::card(ui, "СВІТЛО", |ui| {
        let offset = utc_offset_secs(now);
        let local = now as i64 + offset;
        let (today, minute) = (local.div_euclid(DAY), (local.rem_euclid(DAY) / 60) as u32);
        outlook_lamp(ui, &view.schedule, group, now);
        let plan = view.schedule.days.get(&today).filter(|d| d.group == *group);
        if plan.is_some() {
            plan_table(ui, &[("Сьогодні", today, plan)], minute);
            ui.add_space(4.0);
        }
        if let Ok(history) = view.history.lock() {
            let start = |days: i64| ((today - days + 1) * DAY - offset).max(0) as u64;
            let filled = fill(&history.supply, channel_lights(view, cfg), start(7), now);
            let out = |days: i64| {
                let from = start(days);
                let [_, inverter, battery] = totals(&history.supply, from, now);
                let secs = inverter + battery + light_totals(&filled, from, now).1;
                duration_text(secs as i64)
            };
            ui.horizontal_wrapped(|ui| {
                ui.label("Без світла сьогодні");
                ui.label(RichText::new(out(1)).strong());
                ui.label("· за 7 днів");
                ui.label(RichText::new(out(7)).strong());
            });
        }
        if let Some(r) = reserve {
            let color = charge_color(r.pct);
            ui.horizontal_wrapped(|ui| {
                ui.label("Акумулятор інвертора");
                ui.label(
                    RichText::new(r.pct_text())
                        .strong()
                        .color(color),
                );
                match r.full_in {
                    Some(0) => {
                        ui.label("· заряджено");
                    }
                    Some(minutes) => {
                        let left = duration_text(minutes as i64 * 60);
                        ui.label(RichText::new("· заряджається").color(Level::Ok.color()));
                        ui.label(format!("· повний приблизно через {left}"));
                    }
                    None => {}
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Вистачить приблизно на");
                ui.label(RichText::new(duration_text(r.minutes as i64 * 60)).strong());
                ui.label(format!("за споживання ~{} Вт", r.total_w))
                    .on_hover_text(format!(
                        "ДБЖ ~{} Вт за останні 5 хв, решта — з налаштувань.",
                        r.ups_w
                    ));
            });
            let size = Vec2::new(ui.available_width(), 6.0);
            let (bar, _) = ui.allocate_exact_size(size, Sense::hover());
            ui.painter().rect_filled(bar, 3.0, theme::BORDER);
            let mut full = bar;
            full.set_width(bar.width() * r.pct / 100.0);
            ui.painter().rect_filled(full, 3.0, color);
            ui.add_space(4.0);
        }
        ui.button("Докладніше").clicked()
    })
}

/// What the channel says, unless it was turned off in the settings.
pub fn channel_lights<'a>(view: &'a View, cfg: &Config) -> &'a [Light] {
    if cfg.outage_channel.is_empty() {
        &[]
    } else {
        &view.lights
    }
}

/// "01.01.2027 15:06" from the mirror's UTC time; DTEK's own is local already.
fn updated_text(updated: &str, offset: i64) -> String {
    let utc = updated
        .get(..19)
        .filter(|_| updated.ends_with('Z'))
        .and_then(|s| parse_time(&s.replace('T', " ")));
    let Some(utc) = utc else {
        return updated.into();
    };
    let local = utc + offset;
    let (year, month, day) = civil_from_days(local.div_euclid(DAY));
    let minute = (local.rem_euclid(DAY) / 60) as u32;
    format!("{day:02}.{month:02}.{year} {}", hm(minute))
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
            outlook_lamp(ui, schedule, group, now);
            ui.add_space(4.0);
            plan_table(
                ui,
                &[
                    ("Сьогодні", today, known(today)),
                    ("Завтра", today + 1, known(today + 1)),
                ],
                minute,
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let any_maybe = [today, today + 1]
                    .into_iter()
                    .filter_map(known)
                    .any(|d| !d.maybe.is_empty());
                let mut items = vec![
                    (Cell::On, Cell::On, "Світло є"),
                    (Cell::Off, Cell::Off, "Світла нема"),
                    (Cell::Off, Cell::On, "Перші 30 хв"),
                    (Cell::On, Cell::Off, "Другі 30 хв"),
                ];
                if any_maybe {
                    items.push((Cell::Maybe, Cell::Maybe, "Можливе відключення"));
                }
                for (first, second, label) in items {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                    hour_cell(ui.painter(), rect, first, second);
                    let border = egui::Stroke::new(1.0, theme::WEAK);
                    ui.painter()
                        .rect_stroke(rect, 2.0, border, egui::StrokeKind::Inside);
                    ui.label(RichText::new(label).size(12.5));
                    ui.add_space(10.0);
                }
            });
            if !schedule.updated.is_empty() {
                let offset = utc_offset_secs(now);
                let note = format!("Дані ДТЕК від {}", updated_text(&schedule.updated, offset));
                ui.label(RichText::new(note).size(12.0).color(theme::WEAK));
            }
        },
    );
}

/// The whole tab.
pub fn tab(ui: &mut egui::Ui, view: &View, cfg: &Config) {
    let now = unix_now();
    plan_card(ui, &view.schedule, &cfg.outage_group, now);
    let lights = channel_lights(view, cfg);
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

        // Up to the last reading: the seconds since then are not unknown,
        // just not polled yet.
        let end = periods
            .last()
            .map(|p| p.to)
            .filter(|&t| t <= now && now - t <= GAP_SECS)
            .unwrap_or(now);
        let rows = [("Сьогодні", 1), ("7 днів", 7), ("30 днів", 30)].map(|(label, days)| {
            let from = start(today - days + 1).max(first);
            let [mains, inverter, battery] = totals(periods, from, end);
            let (on, off) = light_totals(&filled, from, end);
            let (with, without) = (mains + on, inverter + battery + off);
            let unknown = end.saturating_sub(from + with + without);
            (label, [with, without], [inverter, battery, unknown])
        });
        // Usually the channel leaves nothing open; then there is no column.
        let any_unknown = rows.iter().any(|r| r.2[2] >= 60);
        let details = if any_unknown { 3 } else { 2 };
        // Even columns over the whole card.
        let columns = (3 + details) as f32;
        let gap = 16.0;
        let column = (ui.available_width() - gap * (columns - 1.0)) / columns;
        egui::Grid::new("supply_totals")
            .spacing([gap, 4.0])
            .min_col_width(column.max(0.0))
            .show(ui, |ui| {
                let weak = |ui: &mut egui::Ui, text: &str| {
                    ui.label(RichText::new(text).color(theme::WEAK));
                };
                ui.label("");
                ui.label("Світло було");
                ui.label("Без світла");
                let heads = ["ПК від інвертора", "ПК від батареї ДБЖ", "Невідомо"];
                for head in &heads[..details] {
                    weak(ui, head);
                }
                ui.end_row();
                for (label, main, rest) in rows {
                    ui.label(label);
                    for secs in main {
                        ui.label(RichText::new(duration_text(secs as i64)).strong());
                    }
                    for &secs in &rest[..details] {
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
        let id = ui.id().with("all_days");
        let long = ui.data(|d| d.get_temp(id).unwrap_or(false));
        let days = if long { DAYS_LONG } else { DAYS_SHORT };
        for day in (first_day.max(today - days + 1)..=today).rev() {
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
        let other = if long {
            "Показати 7 діб"
        } else {
            "Показати 30 діб"
        };
        if ui.button(other).clicked() {
            ui.data_mut(|d| d.insert_temp(id, !long));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_schedule_time_locally() {
        let text = |s| updated_text(s, 2 * 3_600);
        assert_eq!(text("2027-01-01T13:06:05.941Z"), "01.01.2027 15:06");
        assert_eq!(text("2026-12-31T22:01:34.011Z"), "01.01.2027 00:01");
        assert_eq!(text("28.12.2026 20:12"), "28.12.2026 20:12");
    }
}
