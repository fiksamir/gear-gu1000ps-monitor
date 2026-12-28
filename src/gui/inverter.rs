//! The "Інвертор" tab: what the BMS of the inverter's battery says, laid out
//! like its phone app, and how long the whole inverter lasts.

use std::f32::consts::PI;

use eframe::egui::{self, Color32, FontId, Pos2, RichText, Sense, Shape, Stroke, Vec2};

use gear_ups::bms::{Battery, Bms, IDLE_A};
use gear_ups::config::Config;
use gear_ups::events::duration_text;
use gear_ups::reserve::{Reserve, LOW_PCT};

use crate::theme;
use crate::tray::Level;

/// The working range of a LiFePO4 cell, mV, for the bars.
const CELL_MV: (f32, f32) = (2_500.0, 3_650.0);
/// Cells further apart than this are worth a look, mV.
const SPREAD_WARN_MV: u16 = 50;
const HOT_C: f32 = 45.0;

pub fn charge_color(pct: f32) -> Color32 {
    match pct {
        p if p < LOW_PCT => Level::Alarm,
        p if p < 50.0 => Level::Warn,
        _ => Level::Ok,
    }
    .color()
}

fn weak(text: impl Into<String>) -> RichText {
    RichText::new(text).color(theme::WEAK)
}

/// `mains`: the UPS is fed from the mains. The inverter then only charges or
/// is unplugged, and the board, powered from it, may be off with it.
/// Returns true when the user wants the settings.
pub fn tab(
    ui: &mut egui::Ui,
    bms: Option<&Bms>,
    cfg: &Config,
    reserve: Option<Reserve>,
    mains: bool,
    now: u64,
) -> bool {
    let Some(bms) = bms else {
        return no_data(ui, cfg, reserve);
    };
    let fresh = bms.is_fresh(now);
    let b = &bms.battery;
    // The detection of the inverter takes minutes; the current tells at once.
    let mains = mains && !(fresh && b.amps <= -IDLE_A);
    if !fresh {
        theme::card(ui, "", |ui| {
            if mains {
                ui.label(weak("Плата не на зв'язку: мабуть, інвертор вимкнено з мережі. Поки є світло, це нормально. Нижче останні отримані дані, а заряд — оцінка."));
            } else {
                let text = "Плата біля акумулятора давно не передавала нових даних. Нижче останні отримані, а заряд — оцінка.";
                ui.label(RichText::new(text).color(Level::Warn.color()));
            }
        });
    }
    let age = now.saturating_sub(bms.read_at);
    if ui.available_width() >= theme::WIDE_MIN {
        ui.columns(2, |cols| {
            charge_card(&mut cols[0], b, reserve, (fresh, mains), age);
            whole_card(&mut cols[0], b, cfg, reserve, mains);
            power_tiles(&mut cols[1], b, cfg);
            cells_card(&mut cols[1], b);
            health_card(&mut cols[1], bms);
        });
    } else {
        charge_card(ui, b, reserve, (fresh, mains), age);
        power_tiles(ui, b, cfg);
        cells_card(ui, b);
        whole_card(ui, b, cfg, reserve, mains);
        health_card(ui, bms);
    }
    false
}

fn no_data(ui: &mut egui::Ui, cfg: &Config, reserve: Option<Reserve>) -> bool {
    theme::card(ui, "АКУМУЛЯТОР ІНВЕРТОРА", |ui| {
        if cfg.inverter_bms_host.is_empty() {
            ui.label("Тут будуть дані з BMS акумулятора: заряд, струм, напруга комірок.");
            ui.label(weak(
                "Їх читає плата ESP32 біля акумулятора. Вкажіть її адресу в налаштуваннях.",
            ));
        } else {
            ui.label(format!(
                "Чекаємо на перші дані від плати {}.",
                cfg.inverter_bms_host
            ));
            ui.label(weak(
                "Зазвичай це до хвилини. Якщо довше, перевірте живлення плати й адресу.",
            ));
        }
        if let Some(r) = reserve {
            ui.label(format!("Заряд за оцінкою: {}", r.pct_text()));
        }
        ui.add_space(4.0);
        ui.button("Відкрити налаштування").clicked()
    })
}

/// The charge as an arc, what is left in the battery and its switches.
fn charge_card(
    ui: &mut egui::Ui,
    b: &Battery,
    reserve: Option<Reserve>,
    (fresh, mains): (bool, bool),
    age: u64,
) {
    theme::card(ui, "ЗАРЯД", |ui| {
        let estimate = reserve.filter(|r| !fresh && !r.measured);
        let pct = estimate.map_or(b.pct as f32, |r| r.pct);
        let value = estimate.map_or(format!("{} %", b.pct), Reserve::pct_text);
        let state = if !fresh && mains {
            ("плата вимкнена", theme::WEAK)
        } else if !fresh {
            ("немає свіжих даних", Level::Warn.color())
        } else if b.amps >= IDLE_A {
            ("заряджається", Level::Ok.color())
        } else if b.amps <= -IDLE_A {
            ("розряджається", Level::Warn.color())
        } else {
            ("струму немає", theme::WEAK)
        };
        arc(ui, pct, &value, state);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(format!("{:.2} з {:.0} А·год", b.left_ah, b.full_ah))
                    .size(16.0)
                    .strong(),
            );
            let ago = duration_text(age as i64);
            ui.label(weak(format!("прочитано {ago} тому")).size(12.5));
        });
        ui.add_space(6.0);
        let (on, off) = (Level::Ok.color(), Level::Alarm.color());
        let switch = |ui: &mut egui::Ui, what: &str, enabled: bool| {
            let state = if enabled {
                "дозволено"
            } else {
                "вимкнено"
            };
            theme::lamp(
                ui,
                &format!("{what} {state}"),
                true,
                if enabled { on } else { off },
            );
        };
        ui.columns(2, |cols| {
            switch(&mut cols[0], "Заряджання", b.charge_on);
            switch(&mut cols[0], "Розряджання", b.discharge_on);
            theme::lamp(&mut cols[1], "Балансування комірок", b.balancing != 0, on);
            theme::lamp(&mut cols[1], "Спрацював захист", b.protection != 0, off);
        });
        for name in b.protections() {
            ui.label(RichText::new(format!("Захист: {name}")).strong().color(off));
        }
    });
}

fn arc(ui: &mut egui::Ui, pct: f32, value: &str, (state, state_color): (&str, Color32)) {
    let width = ui.available_width();
    let radius = (width / 2.0 - 20.0).clamp(60.0, 120.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, radius + 34.0), Sense::hover());
    let center = Pos2::new(rect.center().x, rect.top() + radius + 12.0);
    let p = ui.painter();
    let part = |to: f32, color: Color32| {
        let at = |i: usize| {
            let a = PI * (1.0 + to * i as f32 / 60.0);
            center + radius * Vec2::new(a.cos(), a.sin())
        };
        let points: Vec<Pos2> = (0..=60).map(at).collect();
        p.circle_filled(points[0], 8.0, color);
        p.circle_filled(points[60], 8.0, color);
        p.add(Shape::line(points, Stroke::new(16.0, color)));
    };
    part(1.0, theme::BORDER);
    let fraction = (pct / 100.0).clamp(0.0, 1.0);
    if fraction > 0.0 {
        part(fraction, charge_color(pct));
    }
    let text = |y: f32, text: &str, size: f32, color: Color32| {
        let at = center - Vec2::new(0.0, y);
        p.text(
            at,
            egui::Align2::CENTER_CENTER,
            text,
            FontId::proportional(size),
            color,
        );
    };
    text(radius * 0.38, value, 42.0, theme::TEXT);
    text(2.0, state, 15.0, state_color);
}

/// The inverter has more batteries than the one with the BMS.
fn one_of_several(b: &Battery, cfg: &Config) -> bool {
    cfg.inverter_battery_ah as f32 > b.full_ah * 1.2
}

fn power_tiles(ui: &mut egui::Ui, b: &Battery, cfg: &Config) {
    let flow = if b.amps >= IDLE_A {
        ("у акумулятор", Level::Ok.color())
    } else if b.amps <= -IDLE_A {
        ("з акумулятора", Level::Warn.color())
    } else {
        ("струму немає", theme::WEAK)
    };
    // The arc tells the direction already.
    let note = if one_of_several(b, cfg) {
        "лише акумулятор із BMS"
    } else {
        flow.0
    };
    // The BMS allows about its capacity in amps.
    let share = b.amps.abs() / b.full_ah.max(1.0);
    let cells = b.cells_mv.len().max(1) as f32;
    let (low, high) = (CELL_MV.0 * cells / 1e3, CELL_MV.1 * cells / 1e3);
    ui.columns(3, |cols| {
        let volts = if b.cells_mv.is_empty() {
            (0.0, theme::WEAK)
        } else {
            ((b.volts - low) / (high - low), Level::Ok.color())
        };
        let value = format!("{:.2} В", b.volts);
        theme::tile(
            &mut cols[0],
            "V",
            "НАПРУГА",
            &value,
            volts,
            "усього акумулятора",
        );
        let value = format!("{:.2} А", b.amps.abs());
        theme::tile(&mut cols[1], "A", "СТРУМ", &value, (share, flow.1), note);
        let value = format!("{:.0} Вт", (b.amps * b.volts).abs());
        theme::tile(
            &mut cols[2],
            "⚡",
            "ПОТУЖНІСТЬ",
            &value,
            (share, flow.1),
            note,
        );
    });
}

fn cells_card(ui: &mut egui::Ui, b: &Battery) {
    let (Some(&low), Some(&high)) = (b.cells_mv.iter().min(), b.cells_mv.iter().max()) else {
        return;
    };
    let volts = |mv: f32| format!("{:.3} В", mv / 1e3);
    theme::card(ui, "КОМІРКИ", |ui| {
        for (i, &mv) in b.cells_mv.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(format!("{}", i + 1));
                ui.label(RichText::new(volts(mv as f32)).strong());
                let note = if i < 32 && b.balancing & (1 << i) != 0 {
                    "балансується"
                } else if low == high {
                    ""
                } else if mv == high {
                    "найвища"
                } else if mv == low {
                    "найнижча"
                } else {
                    ""
                };
                let size = Vec2::new((ui.available_width() - 100.0).max(20.0), 8.0);
                let (bar, _) = ui.allocate_exact_size(size, Sense::hover());
                ui.painter().rect_filled(bar, 4.0, theme::BORDER);
                let mut full = bar;
                let part = (mv as f32 - CELL_MV.0) / (CELL_MV.1 - CELL_MV.0);
                full.set_width(bar.width() * part.clamp(0.0, 1.0));
                ui.painter().rect_filled(full, 4.0, Level::Ok.color());
                ui.label(weak(note).size(12.5));
            });
        }
        ui.add_space(4.0);
        let spread = high - low;
        let mean = b.cells_mv.iter().map(|&mv| mv as f32).sum::<f32>() / b.cells_mv.len() as f32;
        ui.horizontal_wrapped(|ui| {
            ui.label("Середня");
            ui.label(RichText::new(volts(mean)).strong());
            ui.label("· різниця");
            let color = if spread > SPREAD_WARN_MV {
                Level::Warn.color()
            } else {
                theme::TEXT
            };
            ui.label(RichText::new(format!("{spread} мВ")).strong().color(color));
        });
    });
}

/// All batteries of the inverter together, not only the one with the BMS.
fn whole_card(ui: &mut egui::Ui, b: &Battery, cfg: &Config, reserve: Option<Reserve>, mains: bool) {
    theme::card(ui, "УВЕСЬ ІНВЕРТОР", |ui| {
        let Some(r) = reserve else {
            ui.label(weak(
                "Вкажіть у налаштуваннях загальну ємність акумуляторів, щоб бачити, на скільки їх вистачить.",
            ));
            return;
        };
        if mains {
            ui.label("Зараз усе живиться від мережі, не від інвертора.");
        } else {
            ui.horizontal(|ui| {
                let watts = format!("~{} Вт", r.total_w);
                ui.label(RichText::new(watts).size(23.0).strong());
                ui.label(weak("загальне споживання, оцінка"));
            });
        }
        match r.full_in {
            Some(0) => {
                ui.label(RichText::new("Заряджено").strong().color(Level::Ok.color()));
            }
            Some(minutes) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Повний заряд приблизно через");
                    ui.label(RichText::new(duration_text(minutes as i64 * 60)).strong());
                });
            }
            None => {}
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(if mains {
                "Якщо світло зникне, вистачить приблизно на"
            } else {
                "Вистачить приблизно на"
            });
            ui.label(RichText::new(duration_text(r.minutes as i64 * 60)).strong());
        });
        let when = if mains {
            "без світла"
        } else {
            "зараз"
        };
        ui.label(weak(format!(
            "Споживання {when} ~{} Вт: ДБЖ ~{} Вт за його показниками, решта ~{} Вт з налаштувань. Загальна ємність {} А·год.",
            r.total_w,
            r.ups_w,
            r.total_w.saturating_sub(r.ups_w),
            cfg.inverter_battery_ah
        )));
        if one_of_several(b, cfg) {
            ui.label(weak(
                "BMS бачить лише один акумулятор: струм, потужність, А·год і комірки на цій вкладці — тільки його. Вважаємо, що решта заряджені так само.",
            ));
        }
    });
}

fn health_card(ui: &mut egui::Ui, bms: &Bms) {
    let b = &bms.battery;
    theme::card(ui, "СТАН", |ui| {
        let row = |ui: &mut egui::Ui, what: &str, value: String, color: Color32| {
            ui.horizontal(|ui| {
                ui.label(what);
                ui.label(RichText::new(value).strong().color(color));
            });
        };
        row(ui, "Циклів заряду", b.cycles.to_string(), theme::TEXT);
        for (i, &t) in b.temps_c.iter().enumerate() {
            let what = if b.temps_c.len() == 1 {
                "Температура".to_string()
            } else {
                format!("Температура, датчик {}", i + 1)
            };
            let color = if t >= HOT_C {
                Level::Alarm.color()
            } else {
                theme::TEXT
            };
            row(ui, &what, format!("{t:.1} °C"), color);
        }
        ui.label(weak(format!(
            "Плата {} чує BMS із рівнем {} дБм.",
            bms.host, b.rssi
        )));
    });
}
