use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, FontId, RichText};

pub use egui_phosphor::regular as icons;

pub fn install(ctx: &egui::Context) {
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
        style.spacing.interact_size.y = 29.0;
        let v = &mut style.visuals;
        v.panel_fill = bg;
        v.window_fill = surface;
        v.extreme_bg_color = nav;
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
    ui.add_sized(
        [ui.available_width(), 34.0],
        egui::Button::new(format!("{icon}   {label}"))
            .frame(false)
            .wrap_mode(egui::TextWrapMode::Extend),
    )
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
    Close,
}

pub fn connection_tab(
    ui: &mut egui::Ui,
    name: &str,
    selected: bool,
    status: ConnectionStatus,
    detail: &str,
) -> (bool, Option<TabAction>) {
    let (label, color) = match status {
        ConnectionStatus::Connected => ("Conectado", hex(0x38ab7c)),
        ConnectionStatus::Connecting => ("Conectando", hex(0xc8952e)),
        ConnectionStatus::Disconnected => ("Desconectado", ui.visuals().weak_text_color()),
    };
    let response = ui.add(
        egui::Button::new(format!("     {name}"))
            .selected(selected)
            .min_size(egui::vec2(96.0, 34.0)),
    );
    let center = response.rect.left_center() + egui::vec2(12.0, 0.0);
    if matches!(status, ConnectionStatus::Disconnected) {
        ui.painter().circle_stroke(center, 3.5, (1.0_f32, color));
    } else {
        ui.painter().circle_filled(center, 3.5, color);
    }
    let mut action = None;
    response.context_menu(|ui| {
        ui.set_min_width(192.0);
        for (icon, label, item) in [
            (icons::COPY, "Duplicar conexão", TabAction::Duplicate),
            (icons::PENCIL_SIMPLE, "Renomear aba", TabAction::Rename),
            (icons::ARROW_CLOCKWISE, "Reconectar", TabAction::Reconnect),
            (icons::X, "Fechar", TabAction::Close),
        ] {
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
    let clicked = response.on_hover_text(tip).clicked();
    if ui
        .small_button(icons::X)
        .on_hover_text("Fechar aba")
        .clicked()
    {
        action = Some(TabAction::Close);
    }
    (clicked, action)
}

pub fn rename_tab(ctx: &egui::Context, id: regulus_core::Uuid, draft: &mut String) -> Option<bool> {
    let modal = egui::Modal::new(egui::Id::new(("rename-tab", id))).show(ctx, |ui| {
        ui.heading("Renomear aba");
        let edit = ui.add(egui::TextEdit::singleline(draft).desired_width(260.0));
        let enter = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            if ui.button("Cancelar").clicked() {
                Some(false)
            } else if ui
                .add_enabled(!draft.trim().is_empty(), egui::Button::new("Renomear"))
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
