use std::{
    collections::VecDeque,
    ops::Range,
    time::{Duration, Instant},
};

use eframe::egui::{self, Color32, FontId, Pos2, Stroke, Ui, vec2};
use regulus_ssh::monitor::{Mount, Sample, User};

use crate::design::icons;

const HISTORY: Duration = Duration::from_secs(300);
const UNKNOWN: &str = "—";
const HOST_BUTTON_HEIGHT: f32 = 22.0;
const GROUPED_HEIGHT: f32 = 32.0;
const METRIC_GAP: f32 = 4.0;
const CONTROL_WIDTH: f32 = 24.0;
const SHORT_WORKSPACE_HEIGHT: f32 = 144.0;

#[derive(Default)]
pub struct Monitor {
    sample: Option<Sample>,
    history: VecDeque<Point>,
    expanded: bool,
    pending: bool,
    retracted: bool,
    page: usize,
}

struct Point {
    time: Instant,
    cpu: Option<f32>,
    memory: Option<f32>,
}

impl Monitor {
    pub fn record(&mut self, sample: Option<Sample>) {
        let time = Instant::now();
        self.history
            .retain(|point| time.duration_since(point.time) <= HISTORY);
        self.history.push_back(Point {
            time,
            cpu: sample.as_ref().and_then(|sample| sample.cpu_percent),
            memory: sample
                .as_ref()
                .and_then(|sample| sample.memory)
                .map(|memory| 100.0 * memory.used as f32 / memory.total as f32),
        });
        self.sample = sample;
        self.pending = false;
    }

    pub fn connecting() -> Self {
        Self {
            pending: true,
            ..Self::default()
        }
    }

    fn frame(ui: &Ui) -> egui::Frame {
        egui::Frame::new()
            .fill(ui.visuals().widgets.noninteractive.bg_fill)
            .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
            .inner_margin(7)
            .outer_margin(egui::Margin {
                top: 6,
                ..Default::default()
            })
            .corner_radius(8)
    }

    fn row_height(&self) -> f32 {
        if self.retracted {
            HOST_BUTTON_HEIGHT
        } else {
            GROUPED_HEIGHT
        }
    }

    pub fn summary_height(&self, ui: &Ui) -> f32 {
        self.row_height() + Self::frame(ui).total_margin().sum().y
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        host: &str,
        online: bool,
        enabled: bool,
        min_terminal_height: f32,
    ) {
        let id = ui.make_persistent_id("ssh-monitor");
        let collapsed_height = self.summary_height(ui);
        let height = ui.available_height();
        if height < min_terminal_height + collapsed_height {
            return;
        }
        let max_details = (height - collapsed_height - min_terminal_height)
            .clamp(0.0, (height * 0.48).clamp(0.0, 234.0));
        let details_overhead = 12.0;
        let details_in_popup = height < SHORT_WORKSPACE_HEIGHT
            || max_details < details_overhead + ui.text_style_height(&egui::TextStyle::Body);
        let expanded = !details_in_popup && self.expanded;
        let fraction = ui.ctx().animate_bool(id, expanded);
        let details = if !details_in_popup {
            fraction * max_details
        } else {
            0.0
        };
        let frame = Self::frame(ui);
        egui::TopBottomPanel::bottom(id)
            .exact_height(collapsed_height + details)
            .frame(egui::Frame::NONE)
            .show_inside(ui, |ui| {
                frame.show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().interact_size.y = self.row_height();
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = METRIC_GAP;
                        ui.spacing_mut().button_padding = vec2(4.0, 2.0);
                        let arrow = if expanded {
                            icons::CARET_DOWN
                        } else {
                            icons::CARET_UP
                        };
                        let label = format!("{arrow}  {host}");
                        let font = egui::TextStyle::Button.resolve(ui.style());
                        let width = ui
                            .painter()
                            .layout_no_wrap(label.clone(), font, ui.visuals().text_color())
                            .size()
                            .x
                            + 2.0 * ui.spacing().button_padding.x
                            + 2.0;
                        let width =
                            width.clamp(88.0, (ui.available_width() * 0.22).clamp(108.0, 144.0));
                        let button = egui::Button::new(label)
                            .small()
                            .truncate()
                            .min_size(vec2(width, HOST_BUTTON_HEIGHT));
                        let button = ui
                            .add_enabled_ui(enabled, |ui| {
                                ui.add_sized([width, HOST_BUTTON_HEIGHT], button)
                            })
                            .inner;
                        let button = if self.sample.is_some() {
                            button.on_hover_text(host)
                        } else {
                            let status = if online && self.pending {
                                "Coletando métricas…"
                            } else {
                                "Monitoramento indisponível"
                            };
                            button.on_hover_text(format!("{host}\n{status}"))
                        };
                        if details_in_popup {
                            let viewport = ui.ctx().content_rect();
                            egui::Popup::menu(&button)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_width((viewport.width() - 32.0).min(360.0));
                                    self.details(ui, (viewport.height() * 0.48).min(192.0));
                                });
                        } else if button.clicked() {
                            self.expanded = !self.expanded;
                            ui.ctx().request_repaint();
                        }
                        self.summary(ui, enabled);
                    });
                    if details > details_overhead {
                        ui.separator();
                        let height = (details - details_overhead).min(ui.available_height());
                        if height >= 1.0 {
                            self.details(ui, height);
                        }
                    }
                });
            });
    }

    fn summary(&mut self, ui: &mut Ui, enabled: bool) {
        let metrics = metrics(self.sample.as_ref());
        let painter = ui.painter();
        let value_font = FontId::monospace(11.0);
        let label_font = FontId::proportional(11.0);
        let labels = metrics.each_ref().map(|metric| {
            painter.layout_no_wrap(
                if self.retracted {
                    metric.icon
                } else {
                    metric.name
                }
                .into(),
                label_font.clone(),
                ui.visuals().weak_text_color(),
            )
        });
        let values = metrics.each_ref().map(|metric| {
            painter.layout_no_wrap(
                metric.value.clone(),
                value_font.clone(),
                ui.visuals().text_color(),
            )
        });
        let widths: [f32; 7] = std::array::from_fn(|index| {
            let label = labels[index].size().x;
            let value = values[index].size().x;
            METRIC_GAP
                + if self.retracted {
                    label + METRIC_GAP + value
                } else {
                    label.max(value)
                }
        });
        let available = (ui.available_width() - CONTROL_WIDTH - METRIC_GAP).max(0.0);
        let paged = metrics_width(&widths) > available;
        let budget = if paged {
            (available - 2.0 * (CONTROL_WIDTH + METRIC_GAP)).max(0.0)
        } else {
            available
        };
        let pages = metric_pages(&widths, budget);
        self.page = self.page.min(pages.len() - 1);
        let (icon, label) = if self.retracted {
            (icons::ARROWS_OUT_LINE_VERTICAL, "Agrupar métricas")
        } else {
            (icons::ARROWS_IN_LINE_VERTICAL, "Retrair barra")
        };
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let toggle = summary_button(ui, icon, label, enabled);
            if paged {
                if summary_button(
                    ui,
                    icons::CARET_RIGHT,
                    "Próximas métricas",
                    enabled && self.page + 1 < pages.len(),
                ) {
                    self.page += 1;
                }
                if summary_button(
                    ui,
                    icons::CARET_LEFT,
                    "Métricas anteriores",
                    enabled && self.page > 0,
                ) {
                    self.page -= 1;
                }
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let range = pages[self.page].clone();
                for index in range.clone() {
                    let (rect, response) = ui.allocate_exact_size(
                        vec2(widths[index].min(budget), self.row_height()),
                        egui::Sense::hover(),
                    );
                    let painter = ui.painter().with_clip_rect(rect);
                    let label = &labels[index];
                    let value = &values[index];
                    let left = rect.left() + METRIC_GAP;
                    let (label_pos, value_pos) = if self.retracted {
                        (
                            Pos2::new(left, rect.center().y - label.size().y / 2.0),
                            Pos2::new(
                                left + label.size().x + METRIC_GAP,
                                rect.center().y - value.size().y / 2.0,
                            ),
                        )
                    } else {
                        (
                            Pos2::new(left, rect.center().y - label.size().y),
                            Pos2::new(left, rect.center().y),
                        )
                    };
                    painter.galley(label_pos, label.clone(), ui.visuals().weak_text_color());
                    painter.galley(value_pos, value.clone(), ui.visuals().text_color());
                    if index + 1 < range.end {
                        let x = rect.right() - 0.5;
                        painter.vline(
                            x,
                            rect.y_range().shrink(4.0),
                            ui.visuals().widgets.noninteractive.bg_stroke,
                        );
                    }
                    if self.retracted || widths[index] > budget {
                        response.on_hover_text(format!(
                            "{} · {}",
                            metrics[index].name, metrics[index].value
                        ));
                    }
                }
            });
            if toggle {
                self.retracted = !self.retracted;
                self.page = 0;
            }
        });
    }

    fn details(&self, ui: &mut Ui, height: f32) {
        let wide = ui.available_width() >= 1060.0 && height >= 100.0;
        egui::ScrollArea::vertical()
            .id_salt("monitor-details")
            .max_height(height)
            .min_scrolled_height(0.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if wide {
                    ui.columns_const(|[cpu, memory, mounts, users]| {
                        self.chart(cpu, "CPU", |p| p.cpu, Color32::from_rgb(67, 157, 201));
                        self.chart(
                            memory,
                            "Memória",
                            |p| p.memory,
                            Color32::from_rgb(157, 112, 198),
                        );
                        mounts_panel(mounts, self.sample.as_ref(), Some(height));
                        users_panel(users, self.sample.as_ref(), Some(height));
                    });
                } else {
                    ui.columns_const(|[cpu, memory]| {
                        self.chart(cpu, "CPU", |p| p.cpu, Color32::from_rgb(67, 157, 201));
                        self.chart(
                            memory,
                            "Memória",
                            |p| p.memory,
                            Color32::from_rgb(157, 112, 198),
                        );
                    });
                    ui.separator();
                    mounts_panel(ui, self.sample.as_ref(), None);
                    ui.separator();
                    users_panel(ui, self.sample.as_ref(), None);
                }
            });
    }

    fn chart(&self, ui: &mut Ui, title: &str, value: fn(&Point) -> Option<f32>, color: Color32) {
        let last = self
            .history
            .back()
            .and_then(value)
            .map_or_else(|| UNKNOWN.into(), |v| format!("{v:.0}%"));
        ui.strong(format!("{title} · {last}"));
        let (rect, _) = ui.allocate_exact_size(
            vec2(ui.available_width().max(1.0), 98.0),
            egui::Sense::hover(),
        );
        ui.painter()
            .rect_filled(rect, 4, ui.visuals().extreme_bg_color);
        let rect = rect.shrink(4.0);
        let now = Instant::now();
        let mut previous = None;
        for point in &self.history {
            let age = now.duration_since(point.time).as_secs_f32();
            let position = value(point)
                .filter(|_| age <= HISTORY.as_secs_f32())
                .map(|value| {
                    Pos2::new(
                        rect.right() - rect.width() * (age / HISTORY.as_secs_f32()),
                        rect.bottom() - rect.height() * (value / 100.0),
                    )
                });
            if let Some(p) = position {
                if let Some(previous) = previous {
                    ui.painter()
                        .line_segment([previous, p], Stroke::new(1.5_f32, color));
                } else {
                    ui.painter().circle_filled(p, 2.0, color);
                }
            }
            previous = position;
        }
        ui.weak("Últimos 5 min");
    }
}

fn summary_button(ui: &mut Ui, icon: &str, label: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(icon)
            .small()
            .min_size(vec2(CONTROL_WIDTH, HOST_BUTTON_HEIGHT)),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    response.on_hover_text(label).clicked()
}

fn metrics_width(widths: &[f32]) -> f32 {
    widths.iter().sum::<f32>() + METRIC_GAP * widths.len().saturating_sub(1) as f32
}

fn metric_pages(widths: &[f32; 7], budget: f32) -> Vec<Range<usize>> {
    let mut pages = Vec::new();
    let mut start = 0;
    while start < widths.len() {
        let mut end = start + 1;
        while end < widths.len() && metrics_width(&widths[start..=end]) <= budget {
            end += 1;
        }
        pages.push(start..end);
        start = end;
    }
    pages
}

struct Metric {
    name: &'static str,
    icon: &'static str,
    value: String,
}

fn metrics(sample: Option<&Sample>) -> [Metric; 7] {
    let cpu = sample
        .and_then(|sample| sample.cpu_percent)
        .map_or_else(|| UNKNOWN.into(), |p| format!("{p:.0}%"));
    let memory = sample.and_then(|sample| sample.memory).map_or_else(
        || UNKNOWN.into(),
        |m| compact_pair(size(m.used as f64), size(m.total as f64), "", " / ", ""),
    );
    let root = sample
        .and_then(|sample| sample.mounts.iter().find(|m| m.path == "/"))
        .map_or_else(|| UNKNOWN.into(), |m| format!("{}%", m.percent));
    let net = sample.and_then(|sample| sample.network).map_or_else(
        || UNKNOWN.into(),
        |(down, up)| compact_pair(size(down), size(up), "↓", " ↑", "/s"),
    );
    let up = sample
        .and_then(|sample| sample.uptime)
        .map_or_else(|| UNKNOWN.into(), duration);
    let load = sample.and_then(|sample| sample.load).map_or_else(
        || UNKNOWN.into(),
        |[a, b, c]| format!("{a:.2} {b:.2} {c:.2}"),
    );
    let users = sample
        .and_then(|sample| sample.users.as_ref())
        .map_or_else(|| UNKNOWN.into(), |u| u.len().to_string());
    [
        ("CPU", icons::CPU, cpu),
        ("Memória", icons::MEMORY, memory),
        ("Disco /", icons::HARD_DRIVE, root),
        ("Rede", icons::ARROWS_DOWN_UP, net),
        ("Uptime", icons::CLOCK, up),
        ("Carga", icons::GAUGE, load),
        ("Usuários", icons::USERS, users),
    ]
    .map(|(name, icon, value)| Metric { name, icon, value })
}

fn compact_pair(
    first: String,
    second: String,
    prefix: &str,
    separator: &str,
    suffix: &str,
) -> String {
    if let (Some((value, unit)), Some((_, other_unit))) =
        (first.rsplit_once(' '), second.rsplit_once(' '))
        && unit == other_unit
    {
        return format!("{prefix}{value}{separator}{second}{suffix}");
    }
    format!("{prefix}{first}{suffix}{separator}{second}{suffix}")
}

fn mounts_panel(ui: &mut Ui, sample: Option<&Sample>, height: Option<f32>) {
    ui.strong("Pontos de montagem");
    let Some(mounts) = sample
        .map(|sample| sample.mounts.as_slice())
        .filter(|m| !m.is_empty())
    else {
        ui.weak("Indisponível");
        return;
    };
    list(
        ui,
        "mounts",
        height,
        ["Montagem", "Tipo", "Dispositivo", "Usado / Total", "Uso"],
        mounts,
        |ui, m: &Mount| {
            ui.label(&m.path);
            ui.label(&m.filesystem);
            ui.label(&m.device);
            ui.label(size_pair(m.used, m.total));
            let color = if m.percent >= 85 {
                Color32::from_rgb(220, 70, 72)
            } else if m.percent >= 70 {
                Color32::from_rgb(221, 160, 38)
            } else {
                Color32::from_rgb(43, 169, 123)
            };
            if m.total == 0 {
                ui.weak(UNKNOWN);
            } else {
                ui.add(
                    egui::ProgressBar::new(m.percent as f32 / 100.0)
                        .fill(color)
                        .desired_width(64.0)
                        .text(format!("{}%", m.percent)),
                );
            }
        },
    );
}

fn users_panel(ui: &mut Ui, sample: Option<&Sample>, height: Option<f32>) {
    ui.strong("Usuários conectados");
    let Some(users) = sample.and_then(|s| s.users.as_ref()) else {
        ui.weak("Indisponível");
        return;
    };
    let sessions: usize = users.iter().map(|user| user.sessions).sum();
    ui.weak(format!("{} usuários · {sessions} sessões", users.len()));
    list(
        ui,
        "users",
        height,
        ["Usuário", "Sessões", "Origem", "Conectado há"],
        users,
        |ui, u: &User| {
            ui.label(&u.name);
            ui.label(u.sessions.to_string());
            ui.label(u.origins.join(", "));
            ui.label(duration(u.oldest_seconds));
        },
    );
}

fn list<T, const N: usize>(
    ui: &mut Ui,
    id: &'static str,
    height: Option<f32>,
    headers: [&str; N],
    rows: &[T],
    row: impl Fn(&mut Ui, &T),
) {
    let scroll = match height {
        Some(height) => egui::ScrollArea::both()
            .max_height((height - 50.0).max(0.0))
            .min_scrolled_height(0.0),
        None => egui::ScrollArea::horizontal(),
    };
    scroll.id_salt(id).show(ui, |ui| {
        egui::Grid::new(id).striped(true).show(ui, |ui| {
            for header in headers {
                ui.strong(header);
            }
            ui.end_row();
            for item in rows {
                row(ui, item);
                ui.end_row();
            }
        });
    });
}

fn size_pair(used: u64, total: u64) -> String {
    format!("{} / {}", size(used as f64), size(total as f64))
}

fn size(mut bytes: f64) -> String {
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if unit == "TiB" || bytes < 1024.0 {
            return if unit == "B" {
                format!("{bytes:.0} {unit}")
            } else {
                format!("{bytes:.1} {unit}")
            };
        }
        bytes /= 1024.0;
    }
    unreachable!()
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        3600..86400 => format!("{} h {:02} min", seconds / 3600, (seconds / 60) % 60),
        _ => format!("{} d {} h", seconds / 86400, (seconds / 3600) % 24),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_button_paints_supported_carets_and_the_full_ipv4_address() {
        let ctx = egui::Context::default();
        crate::design::install(&ctx);
        let mut monitor = Monitor::default();
        let host = "100.77.82.76";
        for (expanded, caret) in [(false, icons::CARET_UP), (true, icons::CARET_DOWN)] {
            monitor.expanded = expanded;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0))),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let font = egui::TextStyle::Button.resolve(ui.style());
                        assert!(ui.fonts_mut(|fonts| fonts.has_glyphs(&font, caret)));
                        monitor.show(ui, host, true, true, 100.0);
                    });
                },
            );
            let label = format!("{caret}  {host}");
            assert!(
                output.shapes.iter().any(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else {
                        return false;
                    };
                    text.galley.text() == label
                        && !text.galley.elided
                        && shape.clip_rect.contains_rect(text.visual_bounding_rect())
                }),
                "missing or clipped host button label: {label}"
            );
        }
    }

    #[test]
    fn collapsed_monitor_keeps_the_host_and_metrics_inside_the_clip() {
        let ctx = egui::Context::default();
        crate::design::install(&ctx);
        let mut monitor = Monitor::default();
        monitor.record(Some(Sample {
            cpu_percent: Some(46.0),
            memory: None,
            network: None,
            uptime: None,
            load: None,
            mounts: Vec::new(),
            users: None,
        }));
        for (time, expanded) in [
            (0.0, false),
            (0.01, true),
            (1.0, true),
            (1.01, false),
            (2.0, false),
        ] {
            monitor.expanded = expanded;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 760.0))),
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        monitor.show(ui, "linux.example", true, true, 100.0);
                        egui::SidePanel::right("sftp").show_inside(ui, |ui| {
                            ui.label("SFTP");
                        });
                        ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
                    });
                },
            );
            if time == 0.0 || time == 2.0 {
                for label in ["linux.example", "CPU", "46%"] {
                    let (bounds, clip) = output
                        .shapes
                        .iter()
                        .find_map(|shape| {
                            let egui::Shape::Text(text) = &shape.shape else {
                                return None;
                            };
                            text.galley
                                .text()
                                .ends_with(label)
                                .then(|| (text.visual_bounding_rect(), shape.clip_rect))
                        })
                        .unwrap_or_else(|| panic!("missing footer label: {label}"));
                    assert!(
                        clip.contains_rect(bounds),
                        "{label}: bounds {bounds:?}, clip {clip:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn missing_summary_values_are_dashes_but_measured_zero_is_preserved() {
        assert!(metrics(None).iter().all(|metric| metric.value == UNKNOWN));
        let partial = Sample {
            cpu_percent: Some(0.0),
            memory: None,
            network: Some((0.0, 1024.0)),
            uptime: None,
            load: None,
            mounts: Vec::new(),
            users: Some(Vec::new()),
        };
        assert_eq!(
            metrics(Some(&partial)).map(|metric| metric.value),
            [
                "0%",
                UNKNOWN,
                UNKNOWN,
                "↓0 B/s ↑1.0 KiB/s",
                UNKNOWN,
                UNKNOWN,
                "0"
            ]
        );
    }

    #[test]
    fn retracted_bar_has_tooltips_and_pages_to_every_metric_at_minimum_width() {
        let ctx = egui::Context::default();
        crate::design::install(&ctx);
        let mut monitor = Monitor::default();
        monitor.record(Some(Sample {
            cpu_percent: Some(12.0),
            memory: Some(regulus_ssh::monitor::Memory {
                used: 4 << 30,
                total: 16 << 30,
            }),
            network: Some((38400.0, 12697.0)),
            uptime: Some(709200),
            load: Some([0.23, 0.31, 0.28]),
            mounts: Vec::new(),
            users: Some(Vec::new()),
        }));
        let draw = |monitor: &mut Monitor, time, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(410.0, 220.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        monitor.show(ui, "api-01", true, true, 65.0);
                    });
                },
            )
        };
        let locate = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    let bounds = text.visual_bounding_rect();
                    shape
                        .clip_rect
                        .contains_rect(bounds)
                        .then(|| bounds.center())
                }
                _ => None,
            })
        };
        let click = |pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            vec![egui::Event::PointerMoved(pos), button(true), button(false)]
        };
        draw(&mut monitor, 0.0, vec![]);
        let grouped = draw(&mut monitor, 0.1, vec![]);
        assert!(locate(&grouped, "CPU").is_some());
        let retract = locate(&grouped, icons::ARROWS_IN_LINE_VERTICAL).unwrap();
        draw(&mut monitor, 0.2, click(retract));
        assert!(monitor.retracted && !monitor.expanded);
        let first = draw(&mut monitor, 0.3, vec![]);
        let cpu = locate(&first, icons::CPU).unwrap();
        draw(&mut monitor, 0.4, vec![egui::Event::PointerMoved(cpu)]);
        draw(&mut monitor, 1.0, vec![]);
        let tooltip = draw(&mut monitor, 1.3, vec![]);
        assert!(locate(&tooltip, "CPU · 12%").is_some());

        let expected = metrics(None).map(|metric| metric.icon);
        let mut passed = Vec::new();
        let mut time = 1.4;
        let mut output = first;
        for page in 0..expected.len() {
            passed.extend(
                expected
                    .into_iter()
                    .filter(|icon| locate(&output, icon).is_some()),
            );
            if passed.len() == expected.len() {
                break;
            }
            let next = locate(&output, icons::CARET_RIGHT).expect("next page button");
            draw(&mut monitor, time, click(next));
            assert_eq!(monitor.page, page + 1);
            time += 0.1;
            output = draw(&mut monitor, time, vec![]);
            time += 0.1;
        }
        assert_eq!(passed, expected);
        let prev = locate(&output, icons::CARET_LEFT).unwrap();
        let page = monitor.page;
        draw(&mut monitor, time, click(prev));
        assert_eq!(monitor.page, page - 1);
        let output = draw(&mut monitor, time + 0.1, vec![]);
        let host = locate(&output, &format!("{}  api-01", icons::CARET_UP)).unwrap();
        draw(&mut monitor, time + 0.2, click(host));
        assert!(monitor.expanded && monitor.retracted);
    }

    #[test]
    fn short_window_preserves_terminal_rows_and_hides_details_if_necessary() {
        use crate::{preferences::Preferences, terminal::Terminal};

        let ctx = egui::Context::default();
        crate::design::install(&ctx);
        let mut monitor = Monitor::default();
        let mut terminal = Terminal::default();
        let preferences = Preferences::default();
        let mut short_height = 0.0;
        let mut collapsed_height = 0.0;
        for (time, expanded, spare) in [(0.0, false, 0.0), (1.0, true, 32.0), (2.0, true, 8.0)] {
            monitor.expanded = expanded;
            let height = if expanded {
                short_height + spare
            } else {
                320.0
            };
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(480.0, height))),
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let before = ui.available_height();
                        let min_height = terminal.height_for_rows(ui, preferences, 4);
                        monitor.show(ui, "linux.example", true, true, min_height);
                        let used = before - ui.available_height();
                        if !expanded {
                            collapsed_height = used;
                            short_height = height - before + used + min_height;
                        } else if spare > 12.0 {
                            assert!(used > collapsed_height, "details did not open: {used}");
                        } else {
                            assert_eq!(used, collapsed_height);
                        }
                        terminal.show(ui, false, false, false, false, preferences);
                        assert!(terminal.size.rows >= 4, "only {} rows", terminal.size.rows);
                    });
                },
            );
        }
    }

    #[test]
    fn details_scroll_viewport_fits_below_eguis_default_minimum() {
        let ctx = egui::Context::default();
        let monitor = Monitor::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let top = ui.cursor().top();
                monitor.details(ui, 30.0);
                let used = ui.cursor().top() - top - ui.spacing().item_spacing.y;
                assert!((29.0..=31.0).contains(&used), "viewport used {used} pt");
            });
        });
    }

    #[test]
    fn stacked_list_rows_extend_past_the_outer_viewport() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let output = egui::ScrollArea::vertical()
                    .max_height(40.0)
                    .show(ui, |ui| {
                        ui.add_space(100.0);
                        list(
                            ui,
                            "stacked",
                            None,
                            ["Usuários"],
                            &["Alice", "Bob"],
                            |ui, name| {
                                ui.label(*name);
                            },
                        );
                    });
                assert!(output.content_size.y > 130.0, "{:?}", output.content_size);
            });
        });
    }

    #[test]
    fn expanded_monitor_animates_and_preserves_room_for_the_terminal() {
        let ctx = egui::Context::default();
        let mut monitor = Monitor::default();
        let draw = |monitor: &mut Monitor, time| {
            let mut height = 0.0;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(480.0, 320.0))),
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        monitor.show(ui, "linux.example", true, true, 90.0);
                        height = ui.available_height();
                    });
                },
            );
            height
        };
        let collapsed = draw(&mut monitor, 0.0);
        monitor.expanded = true;
        let opening = draw(&mut monitor, 0.01);
        let expanded = draw(&mut monitor, 1.0);
        assert!(expanded < opening && opening <= collapsed);
        assert!(expanded > 90.0);
        monitor.expanded = false;
        draw(&mut monitor, 1.01);
        assert_eq!(draw(&mut monitor, 2.0), collapsed);
    }
}
