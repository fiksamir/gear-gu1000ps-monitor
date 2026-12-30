//! The window: live state, settings and the service log, all in Ukrainian.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use gear_ups::battery::{self, runtime_text};
use gear_ups::bms::Bms;
use gear_ups::config::{Config, Secret};
use gear_ups::events::{self, Kind as EventKind};
use gear_ups::protocol::{self, Status};
use gear_ups::reserve::{self, Reserve};
use gear_ups::schedule;
use gear_ups::snapshot;
use gear_ups::telegram::BotState;

use crate::backend::{self, Outcome, SvcState, UpdateState, View};
use crate::chart;
use crate::diagram;
use crate::inverter;
use crate::supply;
use crate::theme;
use crate::tray::{Level, Requests, Tray};

const TEST_DELAY_MIN: f64 = 1.0;
/// How long a result message under the status cards stays on screen.
const OUTCOME_OK_TTL: Duration = Duration::from_secs(8);
const OUTCOME_ERR_TTL: Duration = Duration::from_secs(20);
/// Frame interval while the power-flow diagram is animating.
const ANIMATION_FRAME: Duration = Duration::from_millis(50);
const REPO_URL: &str = "https://github.com/fiksamir/gear-gu1000ps-monitor";
/// How long after a `--tray` start the window is hidden again if it shows.
const START_HIDE_WINDOW: Duration = Duration::from_secs(5);
/// Latest Telegram commands shown on the main tab.
const TELEGRAM_FEED_LEN: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Status,
    Chart,
    Power,
    Inverter,
    Events,
    Settings,
}

pub struct GuiApp {
    view: Arc<Mutex<View>>,
    requests: Arc<Requests>,
    tray: Option<Tray>,
    tab: Tab,
    period: chart::PeriodPick,
    chart_order: Vec<chart::Kind>,
    quitting: bool,
    last_alarm: Option<bool>,
    /// Started with `--tray`: eframe still shows the window after its first
    /// frame, so it is hidden again once it appears (within this deadline).
    hide_until: Option<Instant>,
    outcome: Outcome,
    confirm_test: bool,
    saved: Config,
    form: Config,
    settings_msg: Option<Result<String, String>>,
    beeper_outcome: Outcome,
    /// Token typed into the Telegram card, saved by its own button.
    tg_token: String,
    tg_msg: Option<Result<String, String>>,
    /// The result message on screen and when it first appeared.
    outcome_since: Option<(Result<String, String>, Instant)>,
    show_about: bool,
    /// The Events tab shows the whole service log.
    full_log: bool,
    /// The inverter battery's charge being entered, once touched.
    bms_pct: Option<f64>,
    bms_msg: Option<Result<String, String>>,
    about_icon: Option<egui::TextureHandle>,
    update: Arc<Mutex<backend::UpdateState>>,
}

struct Summary {
    level: Level,
    title: String,
    detail: String,
    status: Option<Status>,
    nominal: f32,
    /// The service's counted charge (%) and capacity (Ah).
    counted: Option<(f32, f32)>,
    /// Windows is powering off: the banner counts down every second.
    shutting_down: bool,
    /// On mains, but the input looks fed by a separate battery inverter.
    inverter: bool,
    /// The estimated charge of that inverter's battery.
    reserve: Option<Reserve>,
}

impl GuiApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        view: Arc<Mutex<View>>,
        start_hidden: bool,
    ) -> GuiApp {
        let requests = Arc::new(Requests::default());
        let tray = Tray::new(&cc.egui_ctx, Arc::clone(&requests)).ok();
        let (saved, settings_msg) = match Config::read() {
            Ok(c) => (c.unwrap_or_default(), None),
            Err(e) => (
                Config::default(),
                Some(Err(format!("config.toml пошкоджено: {e}"))),
            ),
        };
        GuiApp {
            view,
            requests,
            tray,
            tab: Tab::Status,
            period: chart::PeriodPick::default(),
            chart_order: chart::load_order(),
            quitting: false,
            last_alarm: None,
            hide_until: start_hidden.then(|| Instant::now() + START_HIDE_WINDOW),
            outcome: Outcome::default(),
            confirm_test: false,
            form: saved.clone(),
            tg_token: saved.telegram_token.0.clone(),
            tg_msg: None,
            saved,
            settings_msg,
            beeper_outcome: Outcome::default(),
            outcome_since: None,
            show_about: false,
            full_log: false,
            bms_pct: None,
            bms_msg: None,
            update: Default::default(),
            about_icon: None,
        }
    }

    fn snapshot_view(&self) -> View {
        self.view.lock().map(|v| v.clone()).unwrap_or_default()
    }
}

/// The reading of the board that is configured now.
fn bms_of<'a>(v: &'a View, cfg: &Config) -> Option<&'a Bms> {
    v.bms.as_deref().filter(|b| b.is_of(cfg))
}

fn mmss(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn on_battery_estimate(
    st: &Status,
    nominal: f32,
    cfg: &Config,
    counted: Option<(f32, f32)>,
) -> (u32, u32) {
    battery::estimate(st, nominal, cfg.ups_power_w, cfg.battery_ah as f32, counted)
}

fn summarize(v: &View, cfg: &Config) -> Summary {
    let mut s = Summary {
        level: Level::Off,
        title: String::new(),
        detail: String::new(),
        status: None,
        nominal: 24.0,
        counted: None,
        shutting_down: false,
        inverter: false,
        reserve: None,
    };
    match &v.direct {
        Some(Ok((st, nominal))) => {
            s.status = Some(st.clone());
            s.nominal = *nominal;
        }
        Some(Err(e)) => s.detail = format!("ДБЖ: {e}"),
        None => {}
    }
    if let Ok(history) = v.history.lock() {
        let lights = supply::channel_lights(v, cfg);
        let loads = reserve::Loads {
            archive: &history.archive,
            recent: &history.samples,
        };
        let now = snapshot::unix_now();
        s.reserve = reserve::estimate(cfg, &history.supply, lights, &loads, bms_of(v, cfg), now);
    }
    match v.service {
        SvcState::NotInstalled => {
            s.title = "Службу не встановлено".into();
            s.detail = "ПК не захищено. Натисніть «Встановити службу».".into();
            return s;
        }
        SvcState::Stopped | SvcState::Unknown => {
            s.title = "Служба GearUps не працює".into();
            s.detail = "ПК не захищено. Запустіть службу.".into();
            return s;
        }
        SvcState::Pending => {
            s.title = "Служба запускається або зупиняється…".into();
            return s;
        }
        SvcState::Running => {}
    }
    let Some(snap) = v.snapshot.as_ref().filter(|s| !s.is_stale()) else {
        s.level = Level::Warn;
        s.title = "Служба не оновлює стан".into();
        s.detail = "Зачекайте кілька секунд або перегляньте журнал.".into();
        return s;
    };
    s.nominal = snap.nominal_battery_v;
    s.counted = snap.battery_charge_pct.zip(snap.battery_capacity_ah);
    let Some(st) = snap.status.clone().filter(|_| snap.connected) else {
        s.level = Level::Alarm;
        s.title = "ДБЖ не підключено".into();
        s.detail = snap.error.clone().unwrap_or_default();
        return s;
    };
    let elapsed = snapshot::unix_now().saturating_sub(snap.updated_unix);
    s.shutting_down = snap.pc_shutdown_requested;
    // Seconds until the requested power-off; zero once it is under way.
    let shutdown_left = snap
        .pc_shutdown_at_unix
        .map(|at| at.saturating_sub(snapshot::unix_now()))
        .filter(|&left| left > 0);
    if let Some(frozen) = snap.frozen_secs {
        s.level = Level::Alarm;
        s.title = "Дані від ДБЖ не оновлюються".into();
        s.detail = format!(
            "ДБЖ уже {} хв повторює той самий стан, тож зникнення мережі не буде помічено. \
             Від'єднайте USB-кабель ДБЖ на 10 секунд і під'єднайте знову.",
            (frozen + elapsed) / 60
        );
    } else if st.shutdown_active() {
        s.level = Level::Alarm;
        s.title = "Заплановано вимкнення ДБЖ".into();
        s.detail = "Вихід ДБЖ скоро вимкнеться. Якщо ви цього не планували, скасуйте.".into();
    } else if st.ups_failed() {
        s.level = Level::Alarm;
        s.title = "ДБЖ повідомляє про несправність".into();
    } else if st.on_battery() {
        s.level = if st.battery_low() {
            Level::Alarm
        } else {
            Level::Warn
        };
        s.title = if st.battery_low() {
            "Від батареї — низький заряд".into()
        } else {
            "Живлення від батареї".into()
        };
        let away = snap.on_battery_secs.unwrap_or(0) + elapsed;
        let (charge, minutes) = on_battery_estimate(&st, s.nominal, cfg, s.counted);
        let battery = format!("Заряд ~{charge} %, вистачить на {}.", runtime_text(minutes));
        s.detail = if snap.pc_shutdown_requested {
            match shutdown_left {
                Some(left) => format!("{battery} ПК вимкнеться через {}.", mmss(left)),
                None => "ПК вимикається.".into(),
            }
        } else if let Some(left) = snap.pc_shutdown_in_secs {
            format!(
                "Без мережі {}. {battery} ПК вимкнеться через {}.",
                mmss(away),
                mmss(left.saturating_sub(elapsed))
            )
        } else {
            format!("Без мережі {}. {battery}", mmss(away))
        };
    } else if snap.pc_shutdown_requested {
        // On mains only a command from Telegram powers the PC off.
        s.level = Level::Warn;
        s.title = match shutdown_left {
            Some(left) => format!("ПК вимкнеться через {}", mmss(left)),
            None => "ПК вимикається".into(),
        };
        s.detail = "Вимкнення за командою з Telegram. Скасувати: /cancel у чаті з ботом.".into();
    } else {
        s.level = Level::Ok;
        let outlook = supply::outlook(&v.schedule, &cfg.outage_group, snapshot::unix_now());
        if let Some(since) = snap.inverter_since_unix {
            s.inverter = true;
            s.title = if snap.inverter_by_bms {
                "Живлення від інвертора".into()
            } else {
                "Схоже, живлення від інвертора".into()
            };
            let lasted = snapshot::unix_now().saturating_sub(since);
            let plan = match outlook {
                Some((true, Some(when))) => format!(" За графіком світло ввімкнуть {when}."),
                Some((false, _)) => " За графіком світло мало б бути.".into(),
                _ => String::new(),
            };
            s.detail = format!(
                "Вже {}. ПК захищено.{plan}",
                events::duration_text(lasted as i64)
            );
            if let Some(r) = s.reserve {
                let left = events::duration_text(r.minutes as i64 * 60);
                s.detail += &format!(" Акумулятора вистачить приблизно на {left}.");
                if r.low() {
                    s.level = Level::Alarm;
                    s.title = format!("Акумулятор інвертора розряджається: {}", r.pct_text());
                }
            }
        } else {
            s.title = "Живлення від мережі".into();
            s.detail = match outlook {
                Some((false, Some(when))) => {
                    format!("ПК захищено. За графіком світло вимкнуть {when}.")
                }
                _ => "ПК захищено.".into(),
            };
            if let Some(r) = s.reserve.filter(|r| r.full_in.is_some_and(|m| m > 0)) {
                s.detail += &format!(" Акумулятор інвертора заряджається: {}.", r.pct_text());
            }
        }
    }
    if cfg.temp_alarm_c > 0 && st.temp_c >= cfg.temp_alarm_c as f32 {
        let hot = format!(
            "ДБЖ гарячий: {:.0} °C (поріг {} °C).",
            st.temp_c, cfg.temp_alarm_c
        );
        if s.level == Level::Ok {
            s.level = Level::Warn;
            s.title = "ДБЖ перегрівається".into();
            s.detail = format!("{hot} Перевірте кулер і вентиляцію.");
        } else {
            s.detail = format!("{} {hot}", s.detail);
        }
    }
    // Not trouble, but not mains either: orange, unless something is worse.
    if s.inverter && s.level == Level::Ok {
        s.level = Level::Warn;
    }
    s.status = Some(st);
    s
}

impl eframe::App for GuiApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(until) = self.hide_until {
            if crate::window_on_screen() {
                crate::hide_window();
                self.hide_until = None;
            } else if Instant::now() >= until {
                self.hide_until = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        if self.requests.quit.swap(false, Ordering::SeqCst) {
            self.quitting = true;
        }

        let summary = summarize(&self.snapshot_view(), &self.saved);
        let mut tooltip = format!("ДБЖ GEAR — {}", summary.title);
        if let Some(st) = &summary.status {
            let w = diagram::watts(st.load_pct, self.saved.ups_power_w);
            tooltip += &format!(
                "\nнавантаження {w} Вт ({} %), вхід {:.0} В",
                st.load_pct, st.input_v
            );
            if st.on_battery() {
                let (charge, minutes) =
                    on_battery_estimate(st, summary.nominal, &self.saved, summary.counted);
                tooltip += &format!(
                    "\nзаряд ~{charge} %, вистачить на {}",
                    runtime_text(minutes)
                );
            }
        }
        if let Some(tray) = &mut self.tray {
            tray.set_state(summary.level, &tooltip);
        }
        // Bring the window up (without taking focus) when real power trouble
        // starts; not for service/USB start-up states, which happen every boot.
        // A secondary monitor may not be on the UPS and go dark, so the
        // window moves to the primary one first.
        let inverter_low = summary.inverter && summary.reserve.is_some_and(Reserve::low);
        let alarm = summary.shutting_down
            || inverter_low
            || summary.status.as_ref().is_some_and(|s| {
                s.on_battery() || s.battery_low() || s.ups_failed() || s.shutdown_active()
            });
        if summary.shutting_down {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if alarm && self.last_alarm == Some(false) {
            crate::move_to_primary_monitor();
            crate::show_window(false);
        }
        if summary.status.is_some() {
            self.last_alarm = Some(alarm);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.quitting {
            self.tray = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            // The close button hides to the tray; "Вийти" in the tray menu quits.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            crate::hide_window();
        }
        let view = self.snapshot_view();
        let summary = summarize(&view, &self.saved);

        let header = egui::Frame::new()
            .fill(theme::BG)
            .inner_margin(egui::Margin {
                left: 16,
                right: 16,
                top: 14,
                bottom: 8,
            });
        egui::Panel::top("banner")
            .frame(header)
            .show_separator_line(false)
            .show(ui, |ui| {
                theme::banner(ui, summary.level.color(), &summary.title, &summary.detail);
                ui.add_space(10.0);
                let tabs = [
                    (Tab::Status, "🏠  Стан"),
                    (Tab::Chart, "📈  Показники"),
                    (Tab::Power, "💡  Світло"),
                    (Tab::Inverter, "🔋  Інвертор"),
                    (Tab::Events, "⚡  Події"),
                    (Tab::Settings, "⚙  Налаштування"),
                ];
                let wide = ui.available_width() >= theme::WIDE_MIN;
                // A narrow window has no room for the icons.
                let tabs = tabs.map(|(tab, label)| {
                    let bare = label.split_once("  ").map_or(label, |(_, text)| text);
                    (tab, if wide { label } else { bare })
                });
                ui.horizontal(|ui| {
                    theme::segmented(ui, &mut self.tab, &tabs);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let about = if wide { "ℹ  Про програму" } else { "ℹ" };
                        if ui.button(about).clicked() {
                            self.show_about = true;
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(theme::page())
            .show(ui, |ui| match self.tab {
                Tab::Status => {
                    egui::ScrollArea::vertical()
                        .id_salt("status")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            self.status_tab(ui, &ctx, &view, &summary);
                        });
                }
                Tab::Chart => {
                    if let Ok(history) = view.history.lock() {
                        chart::show(
                            ui,
                            &history,
                            &mut self.period,
                            &mut self.chart_order,
                            summary.nominal,
                            &self.saved,
                            snapshot::unix_now(),
                        );
                    }
                }
                Tab::Settings => self.settings_tab(ui, &ctx, &view, &summary),
                Tab::Events => {
                    ui.horizontal(|ui| {
                        theme::segmented(
                            ui,
                            &mut self.full_log,
                            &[(false, "Головне"), (true, "Повний журнал служби")],
                        );
                        let right = egui::Layout::right_to_left(egui::Align::Center);
                        ui.with_layout(right, |ui| {
                            if ui.button("Відкрити папку").clicked() {
                                backend::open_data_dir();
                            }
                        });
                    });
                    ui.add_space(theme::GAP);
                    if self.full_log {
                        log_tab(ui, &view);
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("events")
                            .auto_shrink([false, false])
                            .show(ui, |ui| events_tab(ui, &view));
                    }
                }
                Tab::Power => {
                    egui::ScrollArea::vertical()
                        .id_salt("power")
                        .auto_shrink([false, false])
                        .show(ui, |ui| supply::tab(ui, &view, &self.saved));
                }
                Tab::Inverter => {
                    let bms = bms_of(&view, &self.saved);
                    let mains =
                        !summary.inverter && summary.status.as_ref().is_some_and(|s| !s.on_battery());
                    let to_settings = egui::ScrollArea::vertical()
                        .id_salt("inverter")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let now = snapshot::unix_now();
                            inverter::tab(ui, bms, &self.saved, summary.reserve, mains, now)
                        })
                        .inner;
                    if to_settings {
                        self.tab = Tab::Settings;
                    }
                }
            });

        if self.confirm_test {
            self.test_dialog(&ctx);
        }
        if self.show_about {
            self.about_dialog(&ctx, &view, &summary);
        }
    }
}

impl GuiApp {
    fn status_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        view: &View,
        summary: &Summary,
    ) {
        match &summary.status {
            // Wide window: the diagram on the left, numbers and buttons on
            // the right, so everything fits without scrolling.
            Some(st) if ui.available_width() >= theme::WIDE_MIN => {
                ui.columns(2, |cols| {
                    let (left, right) = cols.split_at_mut(1);
                    let (left, right) = (&mut left[0], &mut right[0]);
                    self.diagram_card(left, ctx, view, st, summary);
                    theme::card(left, "ІНДИКАТОРИ", |ui| {
                        diagram::indicators(ui, st)
                    });
                    self.telegram_feed(left, view);
                    self.tiles(right, st, summary);
                    self.urgent_actions(right, ctx, view, summary);
                    self.light_card(right, view, summary.reserve);
                });
            }
            Some(st) => {
                self.diagram_card(ui, ctx, view, st, summary);
                self.tiles(ui, st, summary);
                self.urgent_actions(ui, ctx, view, summary);
                self.light_card(ui, view, summary.reserve);
                theme::card(ui, "ІНДИКАТОРИ", |ui| diagram::indicators(ui, st));
                self.telegram_feed(ui, view);
            }
            None => {
                theme::card(ui, "", |ui| {
                    ui.label(RichText::new("Немає даних від ДБЖ.").color(theme::WEAK));
                });
                self.urgent_actions(ui, ctx, view, summary);
                self.light_card(ui, view, summary.reserve);
            }
        }
    }

    fn light_card(&mut self, ui: &mut egui::Ui, view: &View, reserve: Option<Reserve>) {
        if supply::status_card(ui, view, &self.saved, reserve) {
            self.tab = Tab::Power;
        }
    }

    /// The bot's state and its latest commands, picked out of the service log.
    fn telegram_feed(&self, ui: &mut egui::Ui, view: &View) {
        let recent: Vec<&events::Event> = view
            .events
            .iter()
            .rev()
            .filter(|e| e.kind == EventKind::Remote)
            .take(TELEGRAM_FEED_LEN)
            .collect();
        if self.saved.telegram_token.is_empty() && recent.is_empty() {
            return;
        }
        let state = view.snapshot.as_ref().and_then(|s| s.telegram.clone());
        let today = gear_ups::winutil::now_string()[..10].to_string();
        theme::card(ui, "TELEGRAM", |ui| {
            let (text, color) = match state {
                Some(BotState::Linked { who, .. }) => {
                    (format!("Прив'язано: {who}"), Level::Ok.color())
                }
                Some(BotState::Pairing { .. }) => (
                    "Чекає на код прив'язки (вкладка «Налаштування»)".into(),
                    Level::Warn.color(),
                ),
                Some(BotState::Connecting) => ("Підключення…".into(), Level::Warn.color()),
                Some(BotState::Error { message }) => (message, Level::Alarm.color()),
                Some(BotState::Off) | None => ("Бот вимкнено".into(), Level::Off.color()),
            };
            theme::lamp(ui, &text, true, color);
            if recent.is_empty() {
                ui.label(RichText::new("Команд ще не було.").color(theme::WEAK));
            }
            for e in recent {
                // "HH:MM" today, "DD.MM HH:MM" before.
                let when = if e.time[..10] == today {
                    e.time[11..16].to_string()
                } else {
                    format!("{}.{} {}", &e.time[8..10], &e.time[5..7], &e.time[11..16])
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(when).monospace().color(theme::WEAK));
                    ui.label(&e.detail);
                });
            }
        });
    }

    fn diagram_card(
        &self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        view: &View,
        st: &Status,
        summary: &Summary,
    ) {
        theme::card(ui, "СХЕМА ЖИВЛЕННЯ", |ui| {
            let charge = summary.counted.map(|(charge, _)| charge.round() as u32);
            if diagram::show(
                ui,
                st,
                summary.nominal,
                self.saved.ups_power_w,
                charge,
                summary.inverter,
            )
                && crate::window_on_screen()
            {
                ctx.request_repaint_after(ANIMATION_FRAME);
            }
            if view.direct.is_some() {
                ui.label(
                    RichText::new("Дані зчитано напряму: служба не працює.").color(theme::WEAK),
                );
            }
        });
    }

    /// On the main tab only what needs doing right now: the service is not
    /// running, or the UPS is about to go off. The rest is in the settings.
    fn urgent_actions(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        view: &View,
        summary: &Summary,
    ) {
        let pending = summary
            .status
            .as_ref()
            .is_some_and(|s| s.shutdown_active());
        let service_down = !matches!(view.service, SvcState::Running | SvcState::Pending);
        if service_down {
            theme::card(ui, "СЛУЖБА GEARUPS", |ui| self.service_buttons(ui, view));
        }
        if pending {
            theme::card(ui, "КЕРУВАННЯ ДБЖ", |ui| self.cancel_button(ui, ctx, true));
        }
        if service_down || pending {
            self.show_outcome(ui, ctx);
        }
    }

    /// What the estimate of the inverter battery's charge is based on. Saved
    /// by the form's button, except the reading, which counts from its moment.
    fn inverter_card(&mut self, ui: &mut egui::Ui, reserve: Option<Reserve>) {
        theme::card(ui, "АКУМУЛЯТОР ІНВЕРТОРА", |ui| {
            let f = &mut self.form;
            let mut row = |label: &str, id: &str, value: &mut u32, (lo, hi, step), unit: &str| {
                ui.horizontal(|ui| {
                    ui.label(label);
                    let mut v = *value as f64;
                    if theme::stepper(ui, id, &mut v, lo, hi, step, 0, unit) {
                        *value = v as u32;
                    }
                });
            };
            let ah = &mut f.inverter_battery_ah;
            row("Ємність (12 В)", "inv_ah", ah, (0.0, 5_000.0, 10.0), "А·год");
            let watts = &mut f.inverter_other_w;
            row("Споживання без ДБЖ", "inv_w", watts, (0.0, 10_000.0, 10.0), "Вт");
            let hours = &mut f.inverter_charge_hours;
            row("Повністю заряджається за", "inv_h", hours, (1.0, 48.0, 1.0), "год");
            let weak = |text: &str| RichText::new(text).color(theme::WEAK);
            ui.label(weak(
                "Загальна ємність усіх акумуляторів; 0 — не показувати. Зберігається кнопкою «Зберегти».",
            ));
            ui.horizontal(|ui| {
                ui.label("Адреса плати з BMS");
                ui.add(
                    egui::TextEdit::singleline(&mut f.inverter_bms_host)
                        .hint_text("gear-bms.local")
                        .desired_width(180.0),
                );
            });
            ui.label(weak(
                "Плата ESP32 біля акумулятора передає його справжній заряд. Порожньо — заряд лише за оцінкою.",
            ));
            let Some(reserve) = reserve else {
                return;
            };
            ui.label(weak(&format!(
                "Зараз разом ~{} Вт, з них ДБЖ ~{} Вт за його показниками.",
                reserve.total_w, reserve.ups_w
            )));
            if reserve.measured {
                return;
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Заряд за застосунком BMS");
                let mut pct = self.bms_pct.unwrap_or(reserve.pct.round() as f64);
                if theme::stepper(ui, "inv_pct", &mut pct, 0.0, 100.0, 1.0, 0, "%") {
                    self.bms_pct = Some(pct);
                }
                if ui.button("Уточнити").clicked() {
                    let mut saved = self.saved.clone();
                    saved.inverter_read_pct = pct as u32;
                    saved.inverter_read_at = snapshot::unix_now();
                    self.bms_msg = Some(match saved.save() {
                        Ok(()) => {
                            self.form.inverter_read_pct = saved.inverter_read_pct;
                            self.form.inverter_read_at = saved.inverter_read_at;
                            self.saved = saved;
                            self.bms_pct = None;
                            Ok("Прийнято, далі рахуємо від цього значення.".into())
                        }
                        Err(e) => Err(format!("Не вдалося зберегти: {e}")),
                    });
                }
            });
            match &self.bms_msg {
                Some(Ok(m)) => ui.label(RichText::new(m).color(Level::Ok.color())),
                Some(Err(e)) => ui.label(RichText::new(e).color(Level::Alarm.color())),
                None => ui.label(weak(
                    "Це оцінка за тривалістю відключень і споживанням. Час від часу звіряйте її із застосунком.",
                )),
            };
        });
    }

    /// Service and UPS maintenance, on the settings tab.
    fn service_card(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        view: &View,
        summary: &Summary,
    ) {
        theme::card(ui, "СЛУЖБА І ДБЖ", |ui| {
            self.service_buttons(ui, view);
            ui.add_space(4.0);
            let pending = summary
                .status
                .as_ref()
                .is_some_and(|s| s.shutdown_active());
            ui.horizontal_wrapped(|ui| {
                self.cancel_button(ui, ctx, pending);
                if ui.button("Перевірити вимкнення ДБЖ…").clicked() {
                    self.confirm_test = true;
                }
            });
            self.show_outcome(ui, ctx);
        });
    }

    fn cancel_button(&self, ui: &mut egui::Ui, ctx: &egui::Context, pending: bool) {
        let text = "Скасувати вимкнення ДБЖ";
        let button = if pending {
            theme::primary(text, Level::Alarm.color())
        } else {
            egui::Button::new(text)
        };
        if ui.add(button).clicked() {
            backend::cancel_ups_shutdown(&self.outcome, ctx);
        }
    }

    fn service_buttons(&self, ui: &mut egui::Ui, view: &View) {
        let (text, color) = match view.service {
            SvcState::Running => ("Служба працює", Level::Ok.color()),
            SvcState::Stopped => ("Службу зупинено", Level::Alarm.color()),
            SvcState::Pending => ("Служба змінює стан…", Level::Warn.color()),
            SvcState::NotInstalled => ("Службу не встановлено", Level::Alarm.color()),
            SvcState::Unknown => ("Стан служби невідомий", Level::Off.color()),
        };
        theme::lamp(ui, text, true, color);
        if view.service == SvcState::Stopped
            && ui
                .add(theme::primary("Запустити службу…", theme::ACCENT))
                .clicked()
        {
            self.set_outcome(backend::start_service());
        }
        let install_label = if view.service == SvcState::NotInstalled {
            "Встановити службу…"
        } else {
            "Перевстановити / оновити службу…"
        };
        if ui
            .button(install_label)
            .on_hover_text("Потрібні права адміністратора")
            .clicked()
        {
            self.set_outcome(backend::install_service());
        }
    }

    /// The result of the last action, for a while.
    fn show_outcome(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if let Some(result) = self.outcome.lock().ok().and_then(|o| o.clone()) {
            let now = Instant::now();
            let since = match &self.outcome_since {
                Some((shown, at)) if *shown == result => *at,
                _ => {
                    self.outcome_since = Some((result.clone(), now));
                    now
                }
            };
            let ttl = if result.is_ok() {
                OUTCOME_OK_TTL
            } else {
                OUTCOME_ERR_TTL
            };
            let age = now - since;
            if age >= ttl {
                if let Ok(mut o) = self.outcome.lock() {
                    *o = None;
                }
                self.outcome_since = None;
            } else {
                ctx.request_repaint_after(ttl - age);
                match result {
                    Ok(m) => ui.label(RichText::new(m).color(Level::Ok.color())),
                    Err(e) => ui.label(RichText::new(e).color(Level::Alarm.color())),
                };
            }
        }
    }

    /// Battery, load and temperature as tiles with gauges.
    fn tiles(&self, ui: &mut egui::Ui, st: &Status, summary: &Summary) {
        let nominal = summary.nominal;
        let volts = format!("{:.1} В", st.battery_v);
        let (battery_value, battery_fill, battery_note) = if st.on_battery() {
            let (charge, minutes) = on_battery_estimate(st, nominal, &self.saved, summary.counted);
            (
                format!("~{charge} %"),
                charge as f32 / 100.0,
                format!("{volts} · вистачить на {}", runtime_text(minutes)),
            )
        } else if let Some(charge) = summary
            .counted
            .map(|(charge, _)| charge.round() as u32)
            .or(st.charge_pct)
        {
            let what = if charge >= 100 {
                "на підзарядці"
            } else {
                "заряджається"
            };
            (
                format!("{charge} %"),
                charge as f32 / 100.0,
                format!("{volts} · {what}"),
            )
        } else if st.battery_float(nominal) {
            ("100 %".to_string(), 1.0, format!("{volts} · на підзарядці"))
        } else {
            let charge = st.charge_estimate_pct(nominal);
            (
                "Заряджається".to_string(),
                charge as f32 / 100.0,
                format!("{volts} · ~{charge} %"),
            )
        };
        let battery_color = if st.battery_low() {
            Level::Alarm.color()
        } else if st.on_battery() {
            Level::Warn.color()
        } else {
            Level::Ok.color()
        };
        let load_color = match st.load_pct {
            0..=59 => Level::Ok.color(),
            60..=84 => Level::Warn.color(),
            _ => Level::Alarm.color(),
        };
        let temp_color = if st.temp_c >= 45.0 {
            Level::Alarm.color()
        } else {
            Level::Ok.color()
        };
        ui.columns(3, |cols| {
            theme::tile(
                &mut cols[0],
                "🔋",
                "БАТАРЕЯ",
                &battery_value,
                (battery_fill, battery_color),
                &battery_note,
            );
            theme::tile(
                &mut cols[1],
                "⚡",
                "НАВАНТАЖЕННЯ",
                &format!("{} Вт", diagram::watts(st.load_pct, self.saved.ups_power_w)),
                (st.load_pct as f32 / 100.0, load_color),
                &format!("{} % з {} Вт", st.load_pct, self.saved.ups_power_w),
            );
            theme::tile(
                &mut cols[2],
                "°C",
                "ТЕМПЕРАТУРА",
                &format!("{:.1} °C", st.temp_c),
                (st.temp_c / 60.0, temp_color),
                if st.temp_c >= 45.0 {
                    "Гаряче"
                } else {
                    "У нормі"
                },
            );
        });
    }

    fn set_outcome(&self, r: Result<String, String>) {
        if let Ok(mut o) = self.outcome.lock() {
            *o = Some(r);
        }
    }

    fn test_dialog(&mut self, ctx: &egui::Context) {
        let secs = protocol::effective_delay_secs(TEST_DELAY_MIN);
        egui::Modal::new(egui::Id::new("confirm_test")).show(ctx, |ui| {
            ui.set_max_width(380.0);
            ui.heading("Перевірити вимкнення ДБЖ?");
            ui.label(format!(
                "ДБЖ отримає команду вимкнути вихід через {secs} с. Якщо не скасувати, \
                 знеструмиться все, що до нього підключено, разом із цим ПК. \
                 ДБЖ може лишитися вимкненим, доки не натиснете його кнопку."
            ));
            ui.label("Після перевірки одразу натисніть «Скасувати вимкнення ДБЖ».");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .button(RichText::new("Так, надіслати команду").color(Level::Alarm.color()))
                    .clicked()
                {
                    backend::test_ups_off(&self.outcome, ctx, TEST_DELAY_MIN);
                    self.confirm_test = false;
                }
                if ui.button("Ні").clicked() {
                    self.confirm_test = false;
                }
            });
        });
    }

    /// Name, version and build, what the program is talking to, links.
    /// "Перевірити оновлення" and, when GitHub has a newer release, its notes
    /// and the button that installs it.
    fn update_section(&self, ui: &mut egui::Ui, ctx: &egui::Context, summary: &Summary) {
        let state = self.update.lock().map(|s| s.clone()).unwrap_or_default();
        let check = |ui: &mut egui::Ui, label: &str| {
            if ui.button(label).clicked() {
                backend::check_update(&self.update, ctx);
            }
        };
        match state {
            UpdateState::Idle => check(ui, "Перевірити оновлення"),
            UpdateState::Checking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Перевіряю оновлення на GitHub…");
                });
            }
            UpdateState::UpToDate(latest) => {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("✔ Це остання версія ({latest})"))
                            .color(Level::Ok.color()),
                    );
                    check(ui, "Перевірити ще раз");
                });
            }
            UpdateState::Available(release) => {
                ui.label(
                    RichText::new(format!("Доступна нова версія {}", release.version))
                        .strong()
                        .color(theme::ACCENT),
                );
                if !release.notes.trim().is_empty() {
                    egui::ScrollArea::vertical()
                        .max_height(160.0)
                        .show(ui, |ui| {
                            ui.label(release.notes.replace("**", ""));
                        });
                }
                ui.add_space(6.0);
                // Reinstalling restarts the service, which loses the time
                // on battery and so delays the shutdown.
                let on_battery = summary.status.as_ref().is_some_and(|s| s.on_battery());
                ui.horizontal(|ui| {
                    let button = ui
                        .add_enabled(!on_battery, theme::primary("Оновити", theme::ACCENT))
                        .on_hover_text("Потрібні права адміністратора; служба й вікно перезапустяться")
                        .on_disabled_hover_text("Оновлення можливе, коли є мережа");
                    if button.clicked() {
                        backend::install_update(release.clone(), &self.update, &self.requests, ctx);
                    }
                    if !release.page.is_empty() && ui.link("Сторінка випуску").clicked() {
                        backend::open_url(&release.page);
                    }
                });
            }
            UpdateState::Working(what) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(what);
                });
            }
            UpdateState::Failed(e) => {
                ui.label(RichText::new(e).color(Level::Alarm.color()));
                check(ui, "Спробувати ще раз");
            }
        }
    }

    fn about_dialog(&mut self, ctx: &egui::Context, view: &View, summary: &Summary) {
        let icon = self
            .about_icon
            .get_or_insert_with(|| {
                let rgba = crate::tray::icon_rgba(Level::Ok, 96);
                ctx.load_texture(
                    "about_icon",
                    egui::ColorImage::from_rgba_unmultiplied([96, 96], &rgba),
                    Default::default(),
                )
            })
            .clone();
        let version = match env!("GIT_HASH") {
            "" => env!("CARGO_PKG_VERSION").to_string(),
            hash => format!("{} ({hash})", env!("CARGO_PKG_VERSION")),
        };
        let modal = egui::Modal::new(egui::Id::new("about")).show(ctx, |ui| {
            ui.set_width(460.0);
            egui::Frame::new()
                .fill(theme::ACCENT)
                .corner_radius(10)
                .inner_margin(18)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.add(egui::Image::new((icon.id(), egui::vec2(56.0, 56.0))));
                        ui.add_space(10.0);
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("ДБЖ GEAR")
                                    .size(26.0)
                                    .strong()
                                    .color(egui::Color32::WHITE),
                            );
                            ui.label(
                                RichText::new("Монітор і захист ПК для GEAR GU-1000PS")
                                    .color(egui::Color32::from_white_alpha(220)),
                            );
                        });
                    });
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(format!("Версія   {version}"))
                            .strong()
                            .color(egui::Color32::WHITE),
                    );
                });
            ui.add_space(12.0);
            let service = match view.service {
                SvcState::Running => "працює",
                SvcState::Stopped => "зупинена",
                SvcState::Pending => "змінює стан",
                SvcState::NotInstalled => "не встановлена",
                SvcState::Unknown => "невідомо",
            };
            let ups = if summary.status.is_some() {
                format!("на зв'язку, батарея {:.0} В", summary.nominal)
            } else {
                "немає зв'язку".to_string()
            };
            let data_dir = gear_ups::winutil::data_dir();
            egui::Grid::new("about_grid")
                .num_columns(2)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    let row = |ui: &mut egui::Ui, k: &str, v: &str| {
                        ui.label(RichText::new(k).color(theme::WEAK));
                        ui.label(v);
                        ui.end_row();
                    };
                    row(ui, "Служба GearUps", service);
                    row(ui, "ДБЖ", &ups);
                    row(ui, "Зв'язок", "USB (0001:0000), протокол Megatec Q1");
                    row(ui, "Дані й журнал", &data_dir.display().to_string());
                });
            ui.add_space(12.0);
            self.update_section(ui, ctx, summary);
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.link("GitHub").clicked() {
                    backend::open_url(REPO_URL);
                }
                ui.add_space(16.0);
                if ui.link("Ліцензія MIT").clicked() {
                    backend::open_url(&format!("{REPO_URL}/blob/main/LICENSE"));
                }
                ui.add_space(16.0);
                if ui.link("Відкрити папку даних").clicked() {
                    backend::open_data_dir();
                }
            });
            ui.add_space(10.0);
            ui.label(
                RichText::new("© 2026 Denys Yevdokymenko. Поширюється за ліцензією MIT.")
                    .size(12.0)
                    .color(theme::WEAK),
            );
            ui.add_space(8.0);
            ui.vertical_centered(|ui| ui.button("Закрити").clicked())
                .inner
        });
        if modal.inner || modal.should_close() {
            self.show_about = false;
        }
    }

    fn settings_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        view: &View,
        summary: &Summary,
    ) {
        let status = summary.status.as_ref();
        egui::ScrollArea::vertical()
            .id_salt("settings")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if ui.available_width() >= theme::WIDE_MIN {
                    ui.columns(2, |cols| {
                        let (left, right) = cols.split_at_mut(1);
                        self.settings_form(&mut left[0]);
                        self.beeper_card(&mut right[0], ctx, status);
                        self.telegram_card(&mut right[0]);
                        self.inverter_card(&mut right[0], summary.reserve);
                        self.service_card(&mut right[0], ctx, view, summary);
                    });
                } else {
                    self.settings_form(ui);
                    self.beeper_card(ui, ctx, status);
                    self.telegram_card(ui);
                    self.inverter_card(ui, summary.reserve);
                    self.service_card(ui, ctx, view, summary);
                }
            });
    }

    /// The beeper lives in the UPS, not in config.toml; the UPS only has a
    /// toggle command and reports the resulting state in status bit 7.
    fn beeper_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, status: Option<&Status>) {
        let result = self.beeper_outcome.lock().ok().and_then(|o| o.clone());
        theme::card(ui, "ЗВУК ДБЖ", |ui| {
            let Some(st) = status else {
                ui.label(RichText::new("Немає зв'язку з ДБЖ.").color(theme::WEAK));
                return;
            };
            ui.label(RichText::new(if st.beeper_on() {
                "Звук увімкнено"
            } else {
                "Звук вимкнено"
            }));
            if ui.button("Перемкнути звук ДБЖ").clicked() {
                if let Ok(mut o) = self.beeper_outcome.lock() {
                    *o = None;
                }
                backend::toggle_ups_beeper(&self.beeper_outcome, ctx);
                // Remembered so the service can set it again after the UPS
                // forgets it.
                let want = Some(!st.beeper_on());
                let mut cfg = self.saved.clone();
                cfg.beeper_on = want;
                if cfg.save().is_ok() {
                    self.saved.beeper_on = want;
                    self.form.beeper_on = want;
                }
            }
            ui.label(
                RichText::new(
                    "Вмикає або вимикає звукові сигнали ДБЖ (зникнення мережі, низький заряд, \
                     перевантаження). Новий стан з'явиться тут за кілька секунд.",
                )
                .color(theme::WEAK),
            );
            match &result {
                Some(Ok(m)) => {
                    ui.label(RichText::new(m).color(Level::Ok.color()));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e).color(Level::Alarm.color()));
                }
                None => {}
            }
        });
    }

    /// The bot token and notifications are saved by this card's own buttons;
    /// the bot itself runs in the service, which reports it in status.json.
    fn telegram_card(&mut self, ui: &mut egui::Ui) {
        let state = self.snapshot_view().snapshot.and_then(|s| s.telegram);
        theme::card(ui, "TELEGRAM", |ui| {
            ui.label(
                RichText::new(
                    "Керування ПК з телефона: стан, вимкнення, гібернація, \
                     а також сповіщення про зникнення мережі.",
                )
                .color(theme::WEAK),
            );
            if self.saved.telegram_token.is_empty() {
                ui.label(RichText::new("Як створити свого бота:").strong());
                ui.horizontal_wrapped(|ui| {
                    ui.label("1. У Telegram відкрийте");
                    if ui.link("@BotFather").clicked() {
                        backend::open_url("https://t.me/BotFather");
                    }
                    ui.label("(офіційний бот Telegram із синьою позначкою) і натисніть «Start».");
                });
                for step in [
                    "2. Надішліть йому /newbot.",
                    "3. Введіть назву бота — будь-яку, наприклад «Мій ДБЖ».",
                    "4. Введіть ім'я бота латиницею, яке закінчується на «bot», наприклад \
                     my_home_ups_bot. Якщо його вже зайнято, BotFather попросить інше.",
                    "5. BotFather надішле повідомлення з токеном — рядком виду 123456789:AAH…. \
                     Скопіюйте токен, вставте в поле нижче й натисніть «Зберегти».",
                    "6. Тут з'явиться шестизначний код. Відкрийте свого бота (посилання t.me/… є \
                     в тому самому повідомленні BotFather), натисніть «Start» і надішліть код.",
                ] {
                    ui.label(step);
                }
                ui.label(
                    RichText::new("Нікому не показуйте токен: з ним будь-хто може керувати ботом.")
                        .color(theme::WEAK),
                );
                ui.add_space(4.0);
            }
            ui.horizontal(|ui| {
                ui.label("Токен бота");
                ui.add(
                    egui::TextEdit::singleline(&mut self.tg_token)
                        .password(true)
                        .hint_text("123456789:AA…")
                        .desired_width(260.0),
                );
            });
            let mut notify = self.saved.telegram_notify;
            let notify_changed = ui
                .checkbox(
                    &mut notify,
                    "Сповіщати про зникнення й відновлення мережі, низький заряд, вимкнення ПК",
                )
                .changed();
            let token = self.tg_token.trim().to_string();
            let (save, turn_off) = ui
                .horizontal(|ui| {
                    let save = ui
                        .add_enabled(
                            token != self.saved.telegram_token.0,
                            theme::primary("Зберегти", theme::ACCENT),
                        )
                        .clicked();
                    let off = !self.saved.telegram_token.is_empty()
                        && ui.button("Вимкнути бота").clicked();
                    (save, off)
                })
                .inner;

            let mut cfg = self.saved.clone();
            cfg.telegram_notify = notify;
            if save {
                if token.is_empty() || token.contains(':') {
                    cfg.telegram_token = Secret(token);
                } else {
                    self.tg_msg = Some(Err(
                        "Це не схоже на токен: він має вигляд 123456789:AA…".into()
                    ));
                }
            }
            if turn_off {
                cfg.telegram_token = Secret::default();
                self.tg_token.clear();
            }
            if cfg != self.saved {
                self.tg_msg = match cfg.save() {
                    Ok(()) => {
                        self.saved.telegram_token = cfg.telegram_token.clone();
                        self.saved.telegram_notify = cfg.telegram_notify;
                        self.form.telegram_token = cfg.telegram_token;
                        self.form.telegram_notify = cfg.telegram_notify;
                        (save || turn_off).then(|| {
                            Ok("Збережено. Служба підхопить зміни протягом хвилини.".into())
                        })
                    }
                    Err(e) => Some(Err(format!("Не вдалося зберегти: {e}"))),
                };
            } else if notify_changed {
                self.tg_msg = None;
            }

            match &state {
                _ if self.saved.telegram_token.is_empty() => {}
                Some(BotState::Connecting) => {
                    ui.label("Підключення до Telegram…");
                }
                Some(BotState::Pairing { bot, code }) => {
                    ui.label(format!(
                        "Бот {bot} працює. Щоб прив'язати свій Telegram, відкрийте чат з {bot} \
                         і надішліть йому код:"
                    ));
                    ui.label(RichText::new(code).monospace().size(22.0).strong());
                    ui.label(
                        RichText::new(
                            "Після прив'язки бот виконуватиме команди лише з вашого чату.",
                        )
                        .color(theme::WEAK),
                    );
                }
                Some(BotState::Linked { bot, who }) => {
                    ui.label(
                        RichText::new(format!("Бот {bot} прив'язано: {who}."))
                            .color(Level::Ok.color()),
                    );
                    ui.label(
                        RichText::new(
                            "Команди в чаті з ботом: /status, /inverter, /shutdown, /hibernate, /cancel. \
                             Вимкнення й гібернація просять підтвердження. Щоб прив'язати \
                             інший акаунт, надішліть боту /unlink.",
                        )
                        .color(theme::WEAK),
                    );
                }
                Some(BotState::Error { message }) => {
                    ui.label(RichText::new(message).color(Level::Alarm.color()));
                }
                Some(BotState::Off) | None => {
                    ui.label(
                        RichText::new("Служба ще не запустила бота. Чи працює служба GearUps?")
                            .color(theme::WEAK),
                    );
                }
            }
            match &self.tg_msg {
                Some(Ok(m)) => {
                    ui.label(RichText::new(m).color(Level::Ok.color()));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e).color(Level::Alarm.color()));
                }
                None => {}
            }
        });
    }

    fn settings_form(&mut self, ui: &mut egui::Ui) {
        let learned = self
            .snapshot_view()
            .snapshot
            .and_then(|snap| Some((snap.battery_capacity_ah?, snap.battery_learned_on?)));
        let f = &mut self.form;
        theme::card(ui, "ЗАХИСТ ПК", |ui| {
            ui.horizontal(|ui| {
                ui.label("Вимкнути ПК, якщо мережі немає довше ніж");
                let mut minutes = (f.on_battery_shutdown_secs / 60) as f64;
                if theme::stepper(ui, "pc_off", &mut minutes, 0.0, 240.0, 1.0, 0, "хв") {
                    f.on_battery_shutdown_secs = minutes as u64 * 60;
                }
            });
            if f.on_battery_shutdown_secs == 0 {
                ui.label(
                    RichText::new("0 хв: ПК не вимикатиметься через тривалу відсутність мережі.")
                        .color(theme::WEAK),
                );
            }
            ui.checkbox(
                &mut f.shutdown_on_battery_low,
                "Вимикати ПК одразу, коли ДБЖ повідомляє про низький заряд",
            );
        });

        theme::card(
            ui,
            "ВИМКНЕННЯ ДБЖ ПІСЛЯ ВИМКНЕННЯ ПК",
            |ui| {
                ui.checkbox(
                    &mut f.ups_off_on_pc_shutdown,
                    "Вимикати ДБЖ, коли Windows вимикається від батареї (не при перезавантаженні чи сні)",
                );
                ui.add_enabled_ui(f.ups_off_on_pc_shutdown, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Затримка перед вимкненням ДБЖ");
                        theme::stepper(
                            ui,
                            "ups_off_delay",
                            &mut f.ups_off_delay_min,
                            0.5,
                            10.0,
                            0.5,
                            1,
                            "хв",
                        );
                    });
                    ui.checkbox(
                        &mut f.ups_return_when_on_battery,
                        "Якщо ПК вимикався від батареї, ДБЖ увімкнеться сам, коли з'явиться мережа",
                    );
                    ui.checkbox(
                        &mut f.skip_when_update_pending,
                        "Не вимикати ДБЖ, коли Windows встановлює оновлення",
                    );
                });
            },
        );

        theme::card(ui, "ВІДКЛЮЧЕННЯ СВІТЛА", |ui| {
            ui.label("Графік для");
            let regions = schedule::REGIONS;
            let name = regions
                .iter()
                .find(|r| r.0 == f.outage_region)
                .map_or("", |r| r.1);
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("outage_region")
                    .selected_text(name)
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for (file, name) in regions {
                            ui.selectable_value(&mut f.outage_region, file.into(), name);
                        }
                    });
                ui.label("група");
                let shown = match f.outage_group.as_str() {
                    "" => "немає",
                    g => g,
                };
                egui::ComboBox::from_id_salt("outage_group")
                    .selected_text(shown)
                    .width(80.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut f.outage_group, String::new(), "немає");
                        for g in (1..=6).flat_map(|a| [format!("{a}.1"), format!("{a}.2")]) {
                            ui.selectable_value(&mut f.outage_group, g.clone(), g);
                        }
                    });
            });
            ui.label(
                RichText::new(
                    "Дані ДТЕК з GitHub (outage-data-ua), оновлюються кожні 15 хв.",
                )
                .color(theme::WEAK),
            );
            ui.horizontal(|ui| {
                ui.label("Telegram-канал");
                ui.add(
                    egui::TextEdit::singleline(&mut f.outage_channel)
                        .hint_text("напр. svitlobot_…")
                        .desired_width(240.0),
                );
            });
            ui.label(
                RichText::new(
                    "Публічний канал СвітлоБота («Світло зникло», «Світло зʼявилося»): показує, чи було світло, коли ПК вимкнений. Порожньо — не використовувати.",
                )
                .color(theme::WEAK),
            );
        });

        theme::card(ui, "ІНШЕ", |ui| {
            ui.horizontal(|ui| {
                ui.label("Опитувати ДБЖ кожні");
                let mut secs = f.poll_interval_secs as f64;
                if theme::stepper(ui, "poll", &mut secs, 1.0, 60.0, 1.0, 0, "с") {
                    f.poll_interval_secs = secs as u64;
                }
            });
            ui.horizontal(|ui| {
                ui.label("Потужність ДБЖ (для показу навантаження у Вт)");
                let mut watts = f.ups_power_w as f64;
                if theme::stepper(ui, "power", &mut watts, 100.0, 10_000.0, 50.0, 0, "Вт") {
                    f.ups_power_w = watts as u32;
                }
            });
            ui.label(
                RichText::new(
                    "Активна потужність з етикетки ДБЖ, наприклад «1000VA / 600W»: вкажіть 600.",
                )
                .color(theme::WEAK),
            );
            ui.horizontal(|ui| {
                ui.label("Ємність батареї (для оцінки часу роботи)");
                theme::stepper(
                    ui,
                    "battery_ah",
                    &mut f.battery_ah,
                    1.0,
                    500.0,
                    1.0,
                    0,
                    "А·год",
                );
            });
            ui.label(
                RichText::new("Ємність одного блоку з наклейки на батареї. У GU-1000PS зазвичай 2 × 12 В 7 А·год: вкажіть 7.")
                    .color(theme::WEAK),
            );
            let note = match learned {
                Some((ah, on)) => format!(
                    "Реальна ємність за розрядом {on}: ≈{ah:.1} А·год, з неї рахується час роботи. Програма уточнює її щоразу, коли батарея розряджається до сигналу ДБЖ про низький заряд. Після заміни батареї змініть число вище, і уточнення почнеться заново."
                ),
                None => "Програма уточнить реальну ємність, коли батарея вперше розрядиться до сигналу ДБЖ про низький заряд."
                    .into(),
            };
            ui.label(RichText::new(note).color(theme::WEAK));
            ui.horizontal(|ui| {
                ui.label("Попереджати, коли температура ДБЖ досягне");
                let mut temp = f.temp_alarm_c as f64;
                if theme::stepper(ui, "temp_alarm", &mut temp, 0.0, 90.0, 1.0, 0, "°C") {
                    f.temp_alarm_c = temp as u32;
                }
            });
            ui.label(
                RichText::new("Показання датчика ДБЖ. 0 — не попереджати.").color(theme::WEAK),
            );
        });

        ui.horizontal(|ui| {
            let dirty = self.form != self.saved;
            if ui.add_enabled(dirty, theme::primary("Зберегти", theme::ACCENT)).clicked() {
                self.settings_msg = Some(match self.form.save() {
                    Ok(()) => {
                        self.saved = self.form.clone().sanitized();
                        self.form = self.saved.clone();
                        Ok("Збережено. Служба застосує налаштування протягом кількох секунд.".into())
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(
                        "Немає прав на запис config.toml. У картці «Служба і ДБЖ» натисніть «Перевстановити / оновити службу…»: \
                         це надасть права."
                            .into(),
                    ),
                    Err(e) => Err(format!("Не вдалося зберегти: {e}")),
                });
            }
            if ui.add_enabled(dirty, egui::Button::new("Скасувати зміни")).clicked() {
                self.form = self.saved.clone();
                self.settings_msg = None;
            }
            if ui.button("Типові значення").clicked() {
                // The Telegram card has its own buttons; keep the bot. Where
                // the PC is has no typical value either.
                self.form = Config {
                    telegram_token: self.saved.telegram_token.clone(),
                    telegram_notify: self.saved.telegram_notify,
                    outage_region: self.saved.outage_region.clone(),
                    outage_group: self.saved.outage_group.clone(),
                    outage_channel: self.saved.outage_channel.clone(),
                    inverter_battery_ah: self.saved.inverter_battery_ah,
                    inverter_other_w: self.saved.inverter_other_w,
                    inverter_charge_hours: self.saved.inverter_charge_hours,
                    inverter_read_pct: self.saved.inverter_read_pct,
                    inverter_read_at: self.saved.inverter_read_at,
                    inverter_bms_host: self.saved.inverter_bms_host.clone(),
                    ..Config::default()
                };
            }
        });
        match &self.settings_msg {
            Some(Ok(m)) => {
                ui.label(RichText::new(m).color(Level::Ok.color()));
            }
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(Level::Alarm.color()));
            }
            None => {}
        }
    }
}

/// Power cuts and other notable events from the service log, newest first.
fn events_tab(ui: &mut egui::Ui, view: &View) {
    let now = snapshot::unix_now();
    let local_now = now as i64 + chart::utc_offset_secs(now);
    let (count, _) = events::outages_since(&view.events, local_now - 30 * 86400);
    theme::card(ui, "ЗА 30 ДНІВ", |ui| {
        ui.label(if count == 0 {
            "Відключень мережі не було.".to_string()
        } else {
            format!("Відключень мережі: {count}. Скільки не було світла — на вкладці «Світло».")
        });
    });
    theme::card(ui, "ПОДІЇ", |ui| {
        if view.events.is_empty() {
            ui.label(RichText::new("Подій ще не було.").color(theme::WEAK));
        }
        for e in view.events.iter().rev() {
            let color = match e.kind {
                EventKind::PowerLost | EventKind::BatteryLow | EventKind::Fault => {
                    Level::Alarm.color()
                }
                k if k.is_problem() => Level::Warn.color(),
                _ => Level::Ok.color(),
            };
            let mut title = e.title.to_string();
            if let Some(s) = e.on_battery_secs {
                title += &format!(" · від батареї {}", events::duration_text(s));
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new(&e.time[..16]).monospace().color(theme::WEAK));
                theme::lamp(ui, &title, true, color);
            });
            if !e.detail.is_empty() {
                ui.label(RichText::new(&e.detail).size(12.0).color(theme::WEAK));
            }
            ui.add_space(4.0);
        }
    });
}

fn log_tab(ui: &mut egui::Ui, view: &View) {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(12)
        .inner_margin(12)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("log")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if view.log.is_empty() {
                        ui.label(RichText::new("Журнал порожній.").color(theme::WEAK));
                    }
                    // Newest first, like the Events tab.
                    for line in view.log.iter().rev() {
                        ui.label(
                            RichText::new(line)
                                .monospace()
                                .size(12.0)
                                .color(theme::TEXT),
                        );
                    }
                });
        });
}
