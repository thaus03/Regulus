use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, FontId, RichText};

pub use egui_phosphor::regular as icons;

pub fn install(ctx: &egui::Context) {
    ctx.options_mut(|options| options.zoom_with_keyboard = false);
    let mut fonts = FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    for (name, bytes, base, custom) in [
        (
            "Inter",
            &include_bytes!("../assets/fonts/Inter-Regular-subset.ttf")[..],
            FontFamily::Proportional,
            false,
        ),
        (
            "Inter SemiBold",
            &include_bytes!("../assets/fonts/Inter-SemiBold-subset.ttf")[..],
            FontFamily::Proportional,
            true,
        ),
        (
            "JetBrains Mono",
            &include_bytes!("../assets/fonts/JetBrainsMono-Regular-subset.ttf")[..],
            FontFamily::Monospace,
            true,
        ),
        (
            "JetBrains Mono Bold",
            &include_bytes!("../assets/fonts/JetBrainsMono-Bold-subset.ttf")[..],
            FontFamily::Monospace,
            true,
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), FontData::from_static(bytes).into());
        if custom {
            let mut fallbacks = fonts.families[&base].clone();
            fallbacks.insert(0, name.into());
            fonts
                .families
                .insert(FontFamily::Name(name.into()), fallbacks);
        } else {
            fonts
                .families
                .entry(base)
                .or_default()
                .insert(0, name.into());
        }
    }
    ctx.set_fonts(fonts);
    for (theme, colors) in [
        (
            egui::Theme::Dark,
            [
                0x101827, 0x0d1523, 0x172235, 0x1b2940, 0x2a3951, 0xedf3ff, 0xadbad1, 0xa0bdff,
                0x24375c,
            ],
        ),
        (
            egui::Theme::Light,
            [
                0xf2f5fb, 0xe9eff9, 0xffffff, 0xf6f8fd, 0xd7e0ee, 0x152541, 0x475b78, 0x3357a2,
                0xdee9ff,
            ],
        ),
    ] {
        let [
            bg,
            nav,
            surface,
            raised,
            line,
            text,
            muted,
            accent,
            selection,
        ] = colors.map(hex);
        let mut style = match theme {
            egui::Theme::Dark => egui::Style {
                visuals: egui::Visuals::dark(),
                ..Default::default()
            },
            egui::Theme::Light => egui::Style {
                visuals: egui::Visuals::light(),
                ..Default::default()
            },
        };
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.spacing.interact_size.y = 36.0;
        style.spacing.text_edit_width = 250.0;
        style.spacing.menu_margin = egui::Margin::same(8);
        let v = &mut style.visuals;
        v.panel_fill = bg;
        v.window_fill = surface;
        v.extreme_bg_color = nav;
        v.text_edit_bg_color = Some(raised);
        v.faint_bg_color = raised;
        v.override_text_color = Some(text);
        v.window_corner_radius = 12.into();
        v.menu_corner_radius = 10.into();
        v.window_stroke = egui::Stroke::new(1.0_f32, line);
        v.hyperlink_color = accent;
        v.selection.bg_fill = selection;
        v.selection.stroke = egui::Stroke::new(1.0_f32, accent);
        for (widget, fill, fg) in [
            (&mut v.widgets.noninteractive, nav, muted),
            (&mut v.widgets.inactive, surface, text),
            (&mut v.widgets.hovered, raised, text),
            (&mut v.widgets.active, selection, accent),
            (&mut v.widgets.open, raised, accent),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = egui::Stroke::new(1.0_f32, line);
            widget.fg_stroke.color = fg;
            widget.corner_radius = 8.into();
        }
        ctx.set_style_of(theme, style);
    }
}

pub fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

pub fn title(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, FontFamily::Name("Inter SemiBold".into())))
}

pub fn menu_item(ui: &mut egui::Ui, icon: &str, label: &str) -> egui::Response {
    sidebar_item(ui, icon, label, false, false)
}

const MENU_LABEL_INSET: f32 = 38.0;
const MENU_LABEL_SIZE: f32 = 14.0;

pub fn card_menu_item(ui: &mut egui::Ui, icon: &str, label: &str, height: f32) -> egui::Response {
    icon_label_item(ui, icon, label, false, false, height)
}

pub fn menu_label_width(ui: &egui::Ui, label: &str) -> f32 {
    ui.painter()
        .layout_no_wrap(
            label.to_owned(),
            FontId::proportional(MENU_LABEL_SIZE),
            Color32::PLACEHOLDER,
        )
        .size()
        .x
        + MENU_LABEL_INSET
        + 8.0
}

pub fn sidebar_item(
    ui: &mut egui::Ui,
    icon: &str,
    label: &str,
    selected: bool,
    collapsed: bool,
) -> egui::Response {
    icon_label_item(ui, icon, label, selected, collapsed, 40.0)
}

fn icon_label_item(
    ui: &mut egui::Ui,
    icon: &str,
    label: &str,
    selected: bool,
    collapsed: bool,
    height: f32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, label)
    });
    let visual = ui.style().interact_selectable(&response, selected);
    if selected || response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 8, visual.weak_bg_fill);
    }
    let painter = ui.painter().with_clip_rect(rect);
    let color = if selected {
        ui.visuals().hyperlink_color
    } else {
        visual.text_color()
    };
    if collapsed {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            icon,
            FontId::proportional(17.0),
            color,
        );
        response.on_hover_text(label)
    } else {
        painter.text(
            rect.left_center() + egui::vec2(10.0, 0.0),
            egui::Align2::LEFT_CENTER,
            icon,
            FontId::proportional(17.0),
            color,
        );
        painter.text(
            rect.left_center() + egui::vec2(MENU_LABEL_INSET, 0.0),
            egui::Align2::LEFT_CENTER,
            label,
            FontId::proportional(MENU_LABEL_SIZE),
            color,
        );
        response
    }
}

pub fn input(edit: egui::TextEdit<'_>) -> egui::TextEdit<'_> {
    edit.margin(egui::Margin::symmetric(11, 7))
        .min_size(egui::vec2(0.0, 36.0))
}

pub fn primary(ui: &egui::Ui, label: impl Into<String>) -> egui::Button<'static> {
    let dark = ui.visuals().dark_mode;
    egui::Button::new(RichText::new(label.into()).strong().color(if dark {
        hex(0x122343)
    } else {
        Color32::WHITE
    }))
    .fill(if dark { hex(0x8eacff) } else { hex(0x3357a2) })
    .min_size(egui::vec2(110.0, 40.0))
}

pub fn segmented<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    value: &mut T,
    choices: &[(T, &str)],
) -> egui::Response {
    egui::Frame::new()
        .fill(ui.visuals().extreme_bg_color)
        .corner_radius(9)
        .inner_margin(4)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for &(choice, label) in choices {
                    if ui
                        .add(
                            egui::Button::new(label)
                                .selected(*value == choice)
                                .min_size(egui::vec2(64.0, 32.0)),
                        )
                        .clicked()
                    {
                        *value = choice;
                    }
                }
            });
        })
        .response
}

pub fn dialog_heading(ui: &mut egui::Ui, icon: &str, title_text: &str, subtitle: &str) -> bool {
    ui.horizontal(|ui| {
        egui::Frame::new()
            .fill(ui.visuals().selection.bg_fill)
            .corner_radius(10)
            .inner_margin(12)
            .show(ui, |ui| {
                ui.colored_label(ui.visuals().hyperlink_color, RichText::new(icon).size(21.0));
            });
        ui.vertical(|ui| {
            if !subtitle.is_empty() {
                ui.label(RichText::new(subtitle).size(11.0).weak());
            }
            ui.label(title(title_text, 23.0));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(egui::Button::new(icons::X).min_size(egui::vec2(34.0, 34.0)))
                .on_hover_text("Fechar")
                .clicked()
        })
        .inner
    })
    .inner
}

pub fn modal(ctx: &egui::Context, id: egui::Id) -> egui::Modal {
    egui::Modal::new(id)
        .frame(egui::Frame::popup(&ctx.style()).inner_margin(egui::Margin::same(16)))
}

pub fn modal_with_popups(ctx: &egui::Context, id: egui::Id) -> egui::Modal {
    modal(ctx, id).area(egui::Modal::default_area(id).order(egui::Order::Middle))
}

#[cfg(test)]
#[test]
fn modal_popups_remain_interactive_when_the_dialog_is_raised() {
    for combo in [true, false] {
        let ctx = egui::Context::default();
        let mut selected = false;
        let mut frame = |events| {
            let mut popup = None;
            let mut trigger = egui::Rect::NOTHING;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    let dialog = modal_with_popups(ctx, egui::Id::new("dialog")).show(ctx, |ui| {
                        ui.set_min_size(egui::vec2(300.0, 240.0));
                        let content = |ui: &mut egui::Ui| {
                            let option = ui.button("Select option");
                            popup = Some((option.rect.center(), ui.layer_id()));
                            selected |= option.clicked();
                        };
                        trigger = if combo {
                            egui::ComboBox::from_id_salt("combo")
                                .selected_text("Open combo")
                                .show_ui(ui, content)
                                .response
                                .rect
                        } else {
                            let button = ui.button("Open menu");
                            egui::Popup::menu(&button).show(content);
                            button.rect
                        };
                    });
                    ctx.move_to_top(dialog.response.layer_id);
                },
            );
            (trigger.center(), popup)
        };
        let _ = frame(vec![]);
        let (trigger, _) = frame(vec![]);
        let click = |pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            vec![egui::Event::PointerMoved(pos), button(true), button(false)]
        };
        let _ = frame(click(trigger));
        let (pos, layer) = frame(vec![]).1.expect("popup is open");
        assert_eq!(layer.order, egui::Order::Foreground);
        assert_eq!(ctx.layer_id_at(pos), Some(layer));
        let _ = frame(click(pos));
        assert!(selected);
    }
}

#[derive(Clone, Copy)]
pub enum ConnectionStatus {
    Connected,
    Connecting,
    Disconnected,
    Unread,
}

#[derive(Clone, Copy)]
pub enum TabAction {
    Duplicate,
    Rename,
    Reconnect,
    Focus,
    Export,
    Close,
}

pub const TAB_HEIGHT: f32 = 32.0;
const TAB_LEADING: f32 = 8.0;
const TAB_ICON_GAP: f32 = 4.0;
const TAB_CLOSE_WIDTH: f32 = 24.0;
const TAB_STATUS_OFFSET: f32 = 6.0;
const TAB_STATUS_GAP: f32 = 8.0;

pub fn tab_overflow_popup(button: &egui::Response) -> egui::Popup<'_> {
    egui::Popup::menu(button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
}

#[cfg(test)]
#[test]
fn overflow_scrollbar_click_scrolls_without_dismissing_the_popup() {
    let ctx = egui::Context::default();
    let mut button_pos = egui::Pos2::ZERO;
    let mut popup_id = egui::Id::NULL;
    let mut frame = |events| {
        let mut scroll = None;
        let mut item_pos = None;
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(480.0, 320.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let button = ui.button("Abas");
                    button_pos = button.rect.center();
                    let popup = tab_overflow_popup(&button);
                    popup_id = popup.get_id();
                    popup.width(180.0).show(|ui| {
                        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                        let output = egui::ScrollArea::vertical()
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                            )
                            .max_height(120.0)
                            .show(ui, |ui| {
                                for index in 0..20 {
                                    let row = ui.button(format!("Terminal {index}"));
                                    if ui.clip_rect().contains(row.rect.center()) {
                                        item_pos = Some(row.rect.center());
                                    }
                                    if row.clicked() {
                                        ui.close();
                                    }
                                }
                            });
                        let track_id = output.id.with(1_usize);
                        if let Some(bar) = ctx.read_response(track_id) {
                            scroll = Some((
                                egui::pos2(bar.rect.center().x, bar.rect.bottom() - 16.0),
                                output.state.offset.y,
                            ));
                        }
                    });
                });
            },
        );
        (button_pos, popup_id, scroll, item_pos)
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
    let (button, _, _, _) = frame(vec![]);
    frame(click(button));
    let (_, popup, scroll, _) = frame(vec![]);
    let (track, initial_offset) = scroll.expect("overflow is open");
    assert_eq!(initial_offset, 0.0);
    let mut events = click(track);
    let release = events.pop().unwrap();
    frame(events);
    frame(vec![release]);
    assert!(egui::Popup::is_id_open(&ctx, popup));
    let (_, _, scroll, row) = frame(vec![]);
    assert!(scroll.expect("overflow stayed open").1 > initial_offset);
    frame(click(row.expect("a visible row")));
    assert!(!egui::Popup::is_id_open(&ctx, popup));
}

pub fn fit_tabs(
    widths: &[f32],
    active: Option<usize>,
    available: f32,
    gap: f32,
    overflow_width: f32,
) -> Vec<Option<f32>> {
    let capacity = available + gap;
    if widths.iter().map(|width| width + gap).sum::<f32>() <= capacity {
        return widths.iter().copied().map(Some).collect();
    }
    let mut left = (capacity - overflow_width - gap).max(0.0);
    let mut visible = vec![None; widths.len()];
    if let Some(index) = active {
        let width = widths[index].min((left - gap).max(0.0));
        visible[index] = Some(width);
        left -= width + gap;
    }
    for (index, &width) in widths.iter().enumerate() {
        if visible[index].is_none() && width + gap <= left {
            visible[index] = Some(width);
            left -= width + gap;
        }
    }
    visible
}

#[cfg(test)]
#[test]
fn tab_fit_keeps_the_active_tab_visible_and_reserves_room_for_overflow() {
    let widths = [80.0, 102.0, 192.0, 98.0, 120.0];
    let fit = fit_tabs(&widths, Some(4), 320.0, 4.0, 78.0);
    assert_eq!(fit, [Some(80.0), None, None, None, Some(120.0)]);
    assert_eq!(
        fit_tabs(&widths, Some(2), 960.0, 4.0, 78.0),
        widths.map(Some),
    );
    let fit = fit_tabs(&widths, Some(2), 200.0, 4.0, 78.0);
    assert_eq!(fit, [None, None, Some(118.0), None, None]);
}

#[cfg(test)]
#[test]
fn compact_tab_elides_long_names_but_keeps_the_full_status_tooltip() {
    let ctx = egui::Context::default();
    install(&ctx);
    let tab = TabSpec {
        id: regulus_core::Uuid::new_v4(),
        icon: icons::TERMINAL_WINDOW,
        name: "Um nome de terminal muito longo que não cabe na aba",
        status: ConnectionStatus::Unread,
        detail: "",
        flash: false,
    };
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            assert_eq!(tab.width(ui), 192.0);
            assert_eq!(TabSpec { name: "A", ..tab }.width(ui), 80.0);
            connection_tab(
                ui,
                tab,
                192.0,
                false,
                TabMenu {
                    focus: None,
                    terminal_export: true,
                },
            );
            let short = TabSpec {
                name: "web-01",
                ..tab
            };
            connection_tab(
                ui,
                short,
                short.width(ui),
                false,
                TabMenu {
                    focus: None,
                    terminal_export: true,
                },
            );
        });
    });
    assert!(output.shapes.iter().any(|shape| matches!(
        &shape.shape,
        egui::Shape::Text(text) if text.galley.text() == tab.name && text.galley.elided
    )));
    assert!(output.shapes.iter().any(|shape| matches!(
        &shape.shape,
        egui::Shape::Text(text) if text.galley.text() == "web-01" && !text.galley.elided
    )));
    assert_eq!(
        tab.tooltip(),
        format!("{} · Conectado · nova saída não lida", tab.name)
    );
}

#[derive(Clone, Copy)]
pub struct TabSpec<'a> {
    pub id: regulus_core::Uuid,
    pub icon: &'static str,
    pub name: &'a str,
    pub status: ConnectionStatus,
    pub detail: &'a str,
    pub flash: bool,
}

impl TabSpec<'_> {
    fn flash_fill(&self, ui: &egui::Ui) -> Option<Color32> {
        self.flash.then(|| {
            hex(if ui.visuals().dark_mode {
                0x213552
            } else {
                0xdbeafe
            })
        })
    }

    pub fn width(&self, ui: &egui::Ui) -> f32 {
        let font = egui::TextStyle::Button.resolve(ui.style());
        let measure = |text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER)
                .size()
                .x
        };
        (measure(self.name)
            + measure(self.icon)
            + TAB_LEADING
            + TAB_ICON_GAP
            + TAB_CLOSE_WIDTH
            + TAB_STATUS_OFFSET
            + TAB_STATUS_GAP)
            .ceil()
            .clamp(80.0, 192.0)
    }

    fn color(&self, ui: &egui::Ui) -> Color32 {
        let dark = ui.visuals().dark_mode;
        hex(match self.status {
            ConnectionStatus::Connected => {
                if dark {
                    0x7bdab0
                } else {
                    0x176443
                }
            }
            ConnectionStatus::Disconnected => {
                if dark {
                    0xffa4a5
                } else {
                    0xa0252b
                }
            }
            ConnectionStatus::Connecting => {
                if dark {
                    0xf1d08c
                } else {
                    0x805512
                }
            }
            ConnectionStatus::Unread => {
                if dark {
                    0x93c5fd
                } else {
                    0x174f9e
                }
            }
        })
    }

    fn tooltip(&self) -> String {
        let label = match self.status {
            ConnectionStatus::Connected => "Conectado",
            ConnectionStatus::Connecting => "Conectando",
            ConnectionStatus::Disconnected => "Desconectado",
            ConnectionStatus::Unread => "Conectado · nova saída não lida",
        };
        if self.detail.is_empty() || self.detail == label {
            format!("{} · {label}", self.name)
        } else {
            format!("{} · {label}: {}", self.name, self.detail)
        }
    }

    pub fn overflow_item(&self, ui: &mut egui::Ui, menu: TabMenu<'_>) -> (bool, Option<TabAction>) {
        ui.push_id(self.id, |ui| {
            ui.horizontal(|ui| self.overflow_row(ui, menu)).inner
        })
        .inner
    }

    fn overflow_row(&self, ui: &mut egui::Ui, menu: TabMenu<'_>) -> (bool, Option<TabAction>) {
        let indicator = match self.status {
            ConnectionStatus::Connected => icons::DOT_OUTLINE,
            ConnectionStatus::Connecting => icons::HOURGLASS,
            ConnectionStatus::Disconnected => icons::CIRCLE,
            ConnectionStatus::Unread => icons::DIAMOND,
        };
        let mut button = egui::Button::new(
            RichText::new(format!("{}  {}  {}", self.icon, indicator, self.name))
                .color(self.color(ui)),
        )
        .wrap_mode(egui::TextWrapMode::Truncate)
        .frame_when_inactive(false);
        if let Some(fill) = self.flash_fill(ui) {
            button = button
                .frame_when_inactive(true)
                .fill(fill)
                .stroke(egui::Stroke::NONE);
        }
        let height = ui.spacing().interact_size.y;
        let name_width =
            (ui.available_width() - TAB_CLOSE_WIDTH - ui.spacing().item_spacing.x).max(0.0);
        let response = ui.add_sized([name_width, height], button);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), self.tooltip())
        });
        let action = tab_context_menu(&response, menu);
        let clicked = response.on_hover_text(self.tooltip()).clicked();
        let close_label = format!("Fechar aba {}", self.name);
        let close = ui
            .add_sized(
                [TAB_CLOSE_WIDTH, height],
                egui::Button::new(icons::X).frame_when_inactive(false),
            )
            .on_hover_text(&close_label);
        close.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &close_label)
        });
        (
            clicked,
            if close.clicked() {
                Some(TabAction::Close)
            } else {
                action
            },
        )
    }
}

pub struct TabMenu<'a> {
    pub focus: Option<&'a str>,
    pub terminal_export: bool,
}

pub fn connection_tab(
    ui: &mut egui::Ui,
    tab: TabSpec<'_>,
    width: f32,
    selected: bool,
    menu: TabMenu<'_>,
) -> (bool, Option<TabAction>) {
    let color = tab.color(ui);
    let tooltip = tab.tooltip();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, TAB_HEIGHT), egui::Sense::hover());
    let split = rect.right() - TAB_CLOSE_WIDTH;
    let body = egui::Rect::from_min_max(rect.min, egui::pos2(split, rect.bottom()));
    let response = ui.interact(body, ui.id().with("body"), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            ui.is_enabled(),
            selected,
            &tooltip,
        )
    });
    let close = ui
        .interact(
            egui::Rect::from_min_max(egui::pos2(split, rect.top()), rect.max),
            ui.id().with("close"),
            egui::Sense::click(),
        )
        .on_hover_text("Fechar aba");
    close.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Fechar aba")
    });
    let dark = ui.visuals().dark_mode;
    let fill = tab.flash_fill(ui).unwrap_or_else(|| {
        if selected
            || response.hovered()
            || response.has_focus()
            || close.hovered()
            || close.has_focus()
        {
            ui.visuals().widgets.hovered.weak_bg_fill
        } else {
            ui.visuals().faint_bg_color
        }
    });
    ui.painter().rect_filled(rect, 4, fill);
    if selected {
        ui.painter().line_segment(
            [
                rect.left_bottom() + egui::vec2(4.0, -1.0),
                rect.right_bottom() - egui::vec2(4.0, 1.0),
            ],
            (2.0, hex(if dark { 0x98b5fc } else { 0x345daa })),
        );
    }
    let font = egui::TextStyle::Button.resolve(ui.style());
    let icon = ui
        .painter()
        .layout_no_wrap(tab.icon.to_owned(), font.clone(), color);
    let left = rect.left() + TAB_LEADING;
    let icon_width = icon.size().x;
    ui.painter().galley(
        egui::pos2(left, rect.center().y - icon.size().y / 2.0),
        icon,
        color,
    );
    let center = egui::pos2(split - TAB_STATUS_OFFSET, rect.center().y);
    let text_clip = egui::Rect::from_min_max(
        egui::pos2(left + icon_width + TAB_ICON_GAP, rect.top()),
        egui::pos2(center.x - TAB_STATUS_GAP, rect.bottom()),
    );
    let mut job = egui::text::LayoutJob::simple(
        tab.name.to_owned(),
        font.clone(),
        color,
        text_clip.width().max(0.0),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .with_clip_rect(text_clip.intersect(ui.clip_rect()))
        .galley(
            egui::pos2(text_clip.left(), rect.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
    ui.painter().text(
        close.rect.center(),
        egui::Align2::CENTER_CENTER,
        icons::X,
        font,
        ui.style().interact(&close).text_color(),
    );
    match tab.status {
        ConnectionStatus::Connected => {
            ui.painter().circle_filled(center, 3.5, color);
        }
        ConnectionStatus::Disconnected => {
            ui.painter().circle_stroke(center, 3.5, (1.0, color));
        }
        ConnectionStatus::Connecting => {
            ui.painter().line_segment(
                [center - egui::vec2(4.0, 0.0), center + egui::vec2(4.0, 0.0)],
                (1.5, color),
            );
        }
        ConnectionStatus::Unread => {
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    center + egui::vec2(0.0, -4.0),
                    center + egui::vec2(4.0, 0.0),
                    center + egui::vec2(0.0, 4.0),
                    center + egui::vec2(-4.0, 0.0),
                ],
                color,
                egui::Stroke::NONE,
            ));
        }
    }
    let action = tab_context_menu(&response, menu);
    let clicked = response.on_hover_text(tooltip).clicked();
    (
        clicked,
        if close.clicked() {
            Some(TabAction::Close)
        } else {
            action
        },
    )
}

fn tab_context_menu(response: &egui::Response, menu: TabMenu<'_>) -> Option<TabAction> {
    let mut action = None;
    egui::Popup::context_menu(response).width(224.0).show(|ui| {
        ui.set_width(224.0);
        for (icon, label, item) in [
            (icons::COPY, "Duplicar conexão", TabAction::Duplicate),
            (icons::PENCIL_SIMPLE, "Renomear aba", TabAction::Rename),
            (icons::ARROW_CLOCKWISE, "Reconectar", TabAction::Reconnect),
        ]
        .into_iter()
        .chain(
            menu.focus
                .map(|label| (icons::CORNERS_OUT, label, TabAction::Focus)),
        )
        .chain(menu.terminal_export.then_some((
            icons::FLOPPY_DISK,
            "Salvar saída como .txt…",
            TabAction::Export,
        )))
        .chain([(icons::X, "Fechar", TabAction::Close)])
        {
            if menu_item(ui, icon, label).clicked() {
                action = Some(item);
                ui.close();
            }
        }
    });
    action
}

pub fn rename_tab(ctx: &egui::Context, id: regulus_core::Uuid, draft: &mut String) -> Option<bool> {
    let modal = modal(ctx, egui::Id::new(("rename-tab", id))).show(ctx, |ui| {
        ui.heading("Renomear aba");
        let edit = ui.add(input(
            egui::TextEdit::singleline(draft).desired_width(260.0),
        ));
        let enter = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            if ui.button("Cancelar").clicked() {
                Some(false)
            } else if ui
                .add_enabled(!draft.trim().is_empty(), primary(ui, "Renomear"))
                .clicked()
                || (enter && !draft.trim().is_empty())
            {
                Some(true)
            } else {
                None
            }
        })
        .inner
    });
    modal
        .inner
        .or_else(|| modal.should_close().then_some(false))
}
