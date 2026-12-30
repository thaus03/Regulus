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

pub struct TabMenu<'a> {
    pub focus: Option<&'a str>,
    pub terminal_export: bool,
}

pub fn connection_tab(
    ui: &mut egui::Ui,
    icon: &str,
    name: &str,
    selected: bool,
    status: ConnectionStatus,
    detail: &str,
    menu: TabMenu<'_>,
) -> (bool, Option<TabAction>) {
    let (label, color) = match status {
        ConnectionStatus::Connected => ("Conectado", hex(0x38ab7c)),
        ConnectionStatus::Connecting => ("Conectando", hex(0xc8952e)),
        ConnectionStatus::Disconnected => ("Desconectado", ui.visuals().weak_text_color()),
    };
    let text = format!("{icon}  {name}");
    let galley = ui.painter().layout_no_wrap(
        text,
        egui::TextStyle::Button.resolve(ui.style()),
        Color32::PLACEHOLDER,
    );
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2((galley.size().x + 63.0).clamp(104.0, 264.0), TAB_HEIGHT),
        egui::Sense::hover(),
    );
    let split = rect.right() - 25.0;
    let body = egui::Rect::from_min_max(rect.min, egui::pos2(split, rect.bottom()));
    let response = ui.interact(body, ui.id().with("body"), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, name)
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
    let visual = ui.style().interact_selectable(&response, selected);
    ui.painter().rect(
        rect,
        visual.corner_radius,
        visual.weak_bg_fill,
        visual.bg_stroke,
        egui::StrokeKind::Inside,
    );
    let mut text_clip = body.shrink2(egui::vec2(8.0, 0.0));
    text_clip.max.x = split - 18.0;
    ui.painter()
        .with_clip_rect(text_clip.intersect(ui.clip_rect()))
        .galley(
            egui::pos2(text_clip.left(), rect.center().y - galley.size().y / 2.0),
            galley,
            visual.text_color(),
        );
    let center = egui::pos2(split - 9.0, rect.center().y);
    ui.painter().text(
        close.rect.center(),
        egui::Align2::CENTER_CENTER,
        icons::X,
        egui::TextStyle::Button.resolve(ui.style()),
        ui.style().interact(&close).text_color(),
    );
    if matches!(status, ConnectionStatus::Disconnected) {
        ui.painter().circle_stroke(center, 3.5, (1.0_f32, color));
    } else {
        ui.painter().circle_filled(center, 3.5, color);
    }
    let mut action = None;
    egui::Popup::context_menu(&response)
        .width(224.0)
        .show(|ui| {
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
    let tip = if detail.is_empty() || detail == label {
        label.to_owned()
    } else {
        format!("{label}: {detail}")
    };
    let clicked = response.on_hover_text(format!("{name} · {tip}")).clicked();
    if close.clicked() {
        action = Some(TabAction::Close);
    }
    (clicked, action)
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
