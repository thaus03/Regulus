use std::sync::mpsc;

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Direction, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::{
        TermMode,
        cell::{Flags, LineLength},
        color::Colors,
        viewport_to_point,
    },
    vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb},
};
use eframe::egui::{self, Color32, FontId, Key, Modifiers, Pos2, Rect, Vec2};
use regulus_ssh::Size;

use crate::preferences::{Preferences, RightClick, TerminalColors};

const PADDING: f32 = 16.0;
const SCROLLBAR_WIDTH: f32 = 12.0;
const SCROLLBAR_MIN_THUMB_HEIGHT: f32 = 18.0;

struct GridSize(Size);

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        self.0.rows as usize
    }
    fn columns(&self) -> usize {
        self.0.cols as usize
    }
}

struct Listener(mpsc::Sender<Event>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        // Remote clipboard and window requests must not act on the local desktop.
        if matches!(
            event,
            Event::PtyWrite(_) | Event::ColorRequest(..) | Event::TextAreaSizeRequest(_)
        ) {
            let _ = self.0.send(event);
        }
    }
}

pub struct Terminal {
    pub size: Size,
    pub has_focus: bool,
    pub focus_id: Option<egui::Id>,
    received_output: bool,
    zoom_size: Option<f32>,
    last_cell_click: Option<(egui::Id, Point, f64)>,
    scrollbar_grab: Option<f32>,
    term: Term<Listener>,
    parser: Processor,
    replies: mpsc::Receiver<Event>,
    window_size: WindowSize,
}

pub enum TerminalInput {
    Bytes(Vec<u8>),
    Key(Key, Modifiers),
    Paste(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExportScope {
    Screen,
    History,
    Selection,
}

enum ZoomInput {
    ActiveTab {
        allowed: bool,
        sftp_path_focused: bool,
    },
    FocusedTerminal {
        multi_exec: bool,
    },
}

impl Default for Terminal {
    fn default() -> Self {
        let size = Size::default();
        let (sender, replies) = mpsc::channel();
        Self {
            size,
            has_focus: false,
            focus_id: None,
            received_output: false,
            zoom_size: None,
            last_cell_click: None,
            scrollbar_grab: None,
            replies,
            term: Term::new(Default::default(), &GridSize(size), Listener(sender)),
            parser: Processor::new(),
            window_size: WindowSize {
                num_cols: 80,
                num_lines: 24,
                cell_width: 0,
                cell_height: 0,
            },
        }
    }
}

impl Terminal {
    pub fn export_text(&self, scope: ExportScope) -> Option<String> {
        let mut text = String::new();
        let grid = self.term.grid();
        let (start, end) = match scope {
            ExportScope::Selection => {
                let mut text = self.term.selection_to_string()?;
                text.retain(plain_text_character);
                return (!text.is_empty()).then_some(text);
            }
            ExportScope::Screen => {
                let start = -(grid.display_offset() as i32);
                (start, start + grid.screen_lines() as i32 - 1)
            }
            ExportScope::History => (grid.topmost_line().0, grid.bottommost_line().0),
        };
        for line in start..=end {
            let row = &grid[Line(line)];
            for column in 0..row.line_length().0 {
                let cell = &row[Column(column)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                if cell.c == '\t' {
                    text.push(' ');
                } else if plain_text_character(cell.c) {
                    text.push(cell.c);
                }
                text.extend(
                    cell.zerowidth()
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|&c| plain_text_character(c)),
                );
            }
            if !row[grid.last_column()].flags.contains(Flags::WRAPLINE) {
                text.push('\n');
            }
        }
        text.truncate(text.trim_end_matches('\n').len());
        Some(text)
    }

    pub fn restore_size(&mut self, size: Size) {
        if size.cols != self.size.cols || size.rows != self.size.rows {
            self.term.resize(GridSize(size));
        }
        self.size = size;
        self.window_size = WindowSize {
            num_cols: size.cols as u16,
            num_lines: size.rows as u16,
            cell_width: (size.width / size.cols) as u16,
            cell_height: (size.height / size.rows) as u16,
        };
    }

    pub fn reset_for_connection(&mut self) {
        *self = Self {
            zoom_size: self.zoom_size,
            ..Self::default()
        };
    }

    pub fn reset_preserving_history(&mut self) {
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            self.term.swap_alt();
        }
        let mut fresh = Self {
            zoom_size: self.zoom_size,
            received_output: self.received_output,
            ..Self::default()
        };
        fresh.restore_size(self.size);
        let grid = self.term.grid_mut();
        grid.cursor = Default::default();
        grid.saved_cursor = Default::default();
        grid.clear_viewport();
        grid.scroll_display(Scroll::Bottom);
        std::mem::swap(fresh.term.grid_mut(), grid);
        *self = fresh;
    }

    pub fn advance(&mut self, bytes: &[u8], scheme: TerminalColors) -> Vec<Vec<u8>> {
        self.received_output |= !bytes.is_empty();
        self.parser.advance(&mut self.term, bytes);
        self.replies
            .try_iter()
            .map(|event| match event {
                Event::PtyWrite(text) => text.into_bytes(),
                Event::TextAreaSizeRequest(format) => format(self.window_size).into_bytes(),
                Event::ColorRequest(idx, format) => {
                    format(palette_color(idx, self.term.colors(), scheme)).into_bytes()
                }
                _ => unreachable!(),
            })
            .collect()
    }

    fn font(&self, preferences: Preferences) -> FontId {
        let size = self
            .zoom_size
            .unwrap_or(f32::from(preferences.terminal_size));
        if preferences.terminal_custom_font {
            FontId::new(size, egui::FontFamily::Name("JetBrains Mono".into()))
        } else {
            FontId::monospace(size)
        }
    }

    pub fn height_for_rows(&self, ui: &egui::Ui, preferences: Preferences, rows: u16) -> f32 {
        let font = self.font(preferences);
        let row_height = ui.fonts_mut(|fonts| fonts.row_height(&font));
        (row_height * f32::from(rows) + 2.0 * PADDING).ceil()
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        focus: bool,
        online: bool,
        allow_input: bool,
        sftp_path_focused: bool,
        preferences: Preferences,
    ) -> Vec<Vec<u8>> {
        let input = self.show_with_zoom(
            ui,
            focus,
            online && allow_input,
            preferences,
            ZoomInput::ActiveTab {
                allowed: allow_input,
                sftp_path_focused,
            },
        );
        self.encode_input(&input).collect()
    }

    pub fn has_output(&self) -> bool {
        self.received_output
    }

    pub fn show_disconnected(
        &mut self,
        ui: &mut egui::Ui,
        error: &str,
        session: &regulus_core::Session,
        allow_input: bool,
        preferences: Preferences,
    ) -> bool {
        if let Some(id) = self.focus_id.take() {
            ui.memory_mut(|memory| memory.surrender_focus(id));
        }
        self.has_focus = false;
        let (rect, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
        let color = |name| {
            terminal_color(
                Color::Named(name),
                self.term.renderable_content().colors,
                preferences.terminal_colors,
            )
        };
        ui.painter()
            .rect_filled(rect, 10.0, color(NamedColor::Background));
        let width = (rect.width() - 24.0).clamp(1.0, 460.0);
        let text = color(NamedColor::Foreground);
        let message = ui.painter().layout(
            error.to_owned(),
            egui::TextStyle::Body.resolve(ui.style()),
            text,
            width,
        );
        let height = message.size().y
            + ui.text_style_height(&egui::TextStyle::Body)
            + ui.spacing().interact_size.y
            + 2.0 * ui.spacing().item_spacing.y;
        let content = egui::Rect::from_center_size(rect.center(), egui::vec2(width, height));
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(content)
                .layout(egui::Layout::top_down(egui::Align::Center)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(rect));
                ui.label(
                    egui::RichText::new("Sessão SSH desconectada")
                        .strong()
                        .color(text),
                );
                ui.label(message);
                ui.horizontal(|ui| {
                    let reconnect = ui
                        .add_enabled(allow_input, crate::design::primary(ui, "Reconectar"))
                        .clicked();
                    crate::server_monitor::monitor_button(ui, session, allow_input);
                    reconnect
                })
                .inner
            },
        )
        .inner
    }

    pub fn encode_input<'a>(
        &'a self,
        inputs: &'a [TerminalInput],
    ) -> impl Iterator<Item = Vec<u8>> + 'a {
        let mode = *self.term.mode();
        inputs.iter().filter_map(move |input| match input {
            TerminalInput::Bytes(data) => Some(data.clone()),
            TerminalInput::Key(key, modifiers) => key_bytes(*key, *modifiers, mode),
            TerminalInput::Paste(text) => Some(paste_bytes(text, mode)),
        })
    }

    #[cfg(test)]
    pub fn show_input(
        &mut self,
        ui: &mut egui::Ui,
        focus: bool,
        enabled: bool,
        preferences: Preferences,
    ) -> Vec<TerminalInput> {
        self.show_with_zoom(
            ui,
            focus,
            enabled,
            preferences,
            ZoomInput::FocusedTerminal { multi_exec: false },
        )
    }

    pub fn show_multi_exec(
        &mut self,
        ui: &mut egui::Ui,
        focus: bool,
        enabled: bool,
        preferences: Preferences,
    ) -> Vec<TerminalInput> {
        self.show_with_zoom(
            ui,
            focus,
            enabled,
            preferences,
            ZoomInput::FocusedTerminal { multi_exec: true },
        )
    }

    fn show_with_zoom(
        &mut self,
        ui: &mut egui::Ui,
        focus: bool,
        enabled: bool,
        preferences: Preferences,
        zoom: ZoomInput,
    ) -> Vec<TerminalInput> {
        let (id, outer) = ui.allocate_space(ui.available_size());
        let multi_exec = matches!(zoom, ZoomInput::FocusedTerminal { multi_exec: true });
        let id = if multi_exec {
            ui.make_persistent_id("multi-exec-terminal")
        } else {
            id
        };
        let bar = Rect::from_min_max(
            outer.right_top() + Vec2::new(-SCROLLBAR_WIDTH - 2.0, 4.0),
            outer.right_bottom() + Vec2::new(-2.0, -4.0),
        );
        let show_scrollbar = self.term.grid().history_size() > 0
            && !self.term.mode().contains(TermMode::ALT_SCREEN)
            && outer.width() > 2.0 * PADDING
            && bar.height() > 0.0;
        let track_with_arrows = bar.shrink2(Vec2::new(0.0, SCROLLBAR_WIDTH));
        let show_arrows = show_scrollbar && track_with_arrows.height() > SCROLLBAR_MIN_THUMB_HEIGHT;
        let track = if show_arrows { track_with_arrows } else { bar };
        let mut surface = outer;
        if show_scrollbar {
            surface.max.x = bar.min.x;
        }
        let response = ui.interact(surface, id, egui::Sense::click_and_drag());
        let scrollbar = show_scrollbar
            .then(|| ui.interact(track, id.with("scrollback"), egui::Sense::click_and_drag()));
        let arrows = show_arrows.then(|| {
            [
                (1, bar.with_max_y(track.top()), "Rolar uma linha para cima"),
                (
                    -1,
                    bar.with_min_y(track.bottom()),
                    "Rolar uma linha para baixo",
                ),
            ]
            .map(|(lines, rect, label)| {
                let arrow = ui.interact(
                    rect,
                    id.with(("scrollback-arrow", lines)),
                    egui::Sense::CLICK,
                );
                arrow.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
                });
                (lines, arrow)
            })
        });
        let arrow_scroll = arrows.iter().flatten().find_map(|(lines, arrow)| {
            arrow
                .clicked_by(egui::PointerButton::Primary)
                .then_some(*lines)
        });
        self.focus_id = Some(response.id);
        if focus
            || response.clicked()
            || response.drag_started()
            || arrow_scroll.is_some()
            || scrollbar.as_ref().is_some_and(|bar| {
                let primary = egui::PointerButton::Primary;
                bar.clicked_by(primary)
                    || bar.dragged_by(primary)
                    || bar.drag_stopped_by(primary)
                    || (bar.is_pointer_button_down_on()
                        && ui.input(|input| input.pointer.primary_down()))
            })
        {
            response.request_focus();
        }
        let default_size = f32::from(preferences.terminal_size);
        let (zoom_allowed, keyboard_zoom) = match zoom {
            ZoomInput::ActiveTab {
                allowed,
                sftp_path_focused,
            } => {
                let editing_text = ui
                    .memory(|memory| memory.focused())
                    .is_some_and(|id| egui::TextEdit::load_state(ui.ctx(), id).is_some());
                (allowed, allowed && (sftp_path_focused || !editing_text))
            }
            ZoomInput::FocusedTerminal { .. } => (enabled, enabled && response.has_focus()),
        };
        if zoom_allowed && (keyboard_zoom || response.hovered()) {
            ui.input_mut(|input| {
                input.events.retain(|event| {
                    let change = match event {
                        egui::Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } if keyboard_zoom && zoom_modifier(*modifiers) => match key {
                            Key::Plus | Key::Equals => 1.0,
                            Key::Minus => -1.0,
                            Key::Num0 => {
                                self.zoom_size = None;
                                return false;
                            }
                            _ => return true,
                        },
                        egui::Event::MouseWheel {
                            unit,
                            delta,
                            modifiers,
                        } if response.hovered() && zoom_modifier(*modifiers) && delta.y != 0.0 => {
                            match unit {
                                egui::MouseWheelUnit::Point => delta.y / 24.0,
                                egui::MouseWheelUnit::Line => delta.y,
                                egui::MouseWheelUnit::Page => delta.y.signum(),
                            }
                        }
                        _ => return true,
                    };
                    self.zoom_size =
                        Some((self.zoom_size.unwrap_or(default_size) + change).clamp(8.0, 32.0));
                    false
                })
            });
        }
        let mut font = self.font(preferences);
        let padding = if multi_exec {
            Vec2::new(4.0, if outer.height() < 24.0 { 0.0 } else { 1.0 })
        } else {
            Vec2::splat(PADDING)
        };
        let mut rect = outer.shrink2(padding);
        rect.max.x = rect.max.x.min(track.min.x - 4.0);
        let extent = rect.size().max(Vec2::ZERO);
        if multi_exec && extent.y < 76.0 {
            let compact_default = if extent.y < 24.0 { 8.0 } else { 10.0 };
            font.size = (default_size.min(compact_default) + (font.size - default_size)).max(8.0);
        }
        let cell = ui.fonts_mut(|fonts| {
            if multi_exec && self.zoom_size.is_some() && fonts.row_height(&font) > extent.y {
                let mut fits = 8.0;
                let mut overflows = 32.0;
                loop {
                    font.size = f32::midpoint(fits, overflows);
                    if font.size == fits || font.size == overflows {
                        font.size = fits;
                        break;
                    }
                    if fonts.row_height(&font) <= extent.y {
                        fits = font.size;
                    } else {
                        overflows = font.size;
                    }
                }
            }
            Vec2::new(fonts.glyph_width(&font, 'M'), fonts.row_height(&font))
        });
        let cols = (extent.x / cell.x).floor().clamp(2.0, 1000.0) as u16;
        let rows = (extent.y / cell.y).floor().clamp(1.0, 500.0) as u16;
        let scale = ui.ctx().pixels_per_point();
        let size = Size {
            cols: cols.into(),
            rows: rows.into(),
            width: u32::from(cols) * (cell.x * scale).round() as u32,
            height: u32::from(rows) * (cell.y * scale).round() as u32,
        };
        self.restore_size(size);
        if response.hovered()
            || scrollbar.as_ref().is_some_and(egui::Response::hovered)
            || arrows.iter().flatten().any(|(_, arrow)| arrow.hovered())
        {
            let scroll = ui.input_mut(|input| {
                let scroll = input.smooth_scroll_delta.y;
                if scroll.abs() >= 1.0 {
                    input.smooth_scroll_delta.y = 0.0;
                }
                scroll
            });
            if scroll.abs() >= 1.0 {
                self.term.scroll_display(Scroll::Delta(
                    (scroll / cell.y).round().abs().max(1.0) as i32 * scroll.signum() as i32,
                ));
            }
        }
        if let Some(scrollbar) = &scrollbar {
            self.scrollbar_input(scrollbar);
        } else {
            self.scrollbar_grab = None;
        }
        if let Some(lines) = arrow_scroll {
            self.term.scroll_display(Scroll::Delta(lines));
        }
        let mut word_selection = false;
        let previous_click = if ui.input(|input| input.pointer.any_released()) {
            self.last_cell_click.take()
        } else {
            None
        };
        if let Some(pos) = response.interact_pointer_pos() {
            let display_offset = self.term.grid().display_offset();
            let location = |pos: Pos2| {
                let x = ((pos.x - rect.min.x) / cell.x).clamp(0.0, f32::from(cols) - 0.01);
                let row =
                    (((pos.y - rect.min.y) / cell.y).floor() as usize).min(usize::from(rows) - 1);
                let point = viewport_to_point(
                    display_offset,
                    Point::new(row, alacritty_terminal::index::Column(x as usize)),
                );
                let side = if x.fract() < 0.5 {
                    Side::Left
                } else {
                    Side::Right
                };
                (point, side)
            };
            if response.drag_started_by(egui::PointerButton::Primary) {
                let origin = ui
                    .input(|input| input.pointer.press_origin())
                    .unwrap_or(pos);
                let (point, side) = location(origin);
                self.term.selection = Some(Selection::new(SelectionType::Simple, point, side));
            } else if response.clicked() {
                self.term.selection = None;
                if response.clicked_by(egui::PointerButton::Primary) && rect.contains(pos) {
                    let (point, side) = location(pos);
                    let now = ui.input(|input| input.time);
                    let delay = ui
                        .ctx()
                        .options(|options| options.input_options.max_double_click_delay);
                    if previous_click.is_some_and(|(id, cell, time)| {
                        id == response.id && cell == point && now - time < delay
                    }) {
                        let grid = self.term.grid();
                        let character =
                            if grid[point].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                                (point.line < grid.bottommost_line())
                                    .then(|| self.term.expand_wide(point, Direction::Right))
                            } else {
                                Some(point)
                            };
                        if character.is_some_and(|mut character| {
                            if grid[character].flags.contains(Flags::WIDE_CHAR_SPACER) {
                                let Some(column) = character.column.0.checked_sub(1) else {
                                    return false;
                                };
                                character.column.0 = column;
                                if !grid[character].flags.contains(Flags::WIDE_CHAR) {
                                    return false;
                                }
                            }
                            let ch = grid[character].c;
                            !ch.is_whitespace() && !self.term.semantic_escape_chars().contains(ch)
                        }) {
                            self.term.selection =
                                Some(Selection::new(SelectionType::Semantic, point, side));
                            word_selection = true;
                        }
                    } else {
                        self.last_cell_click = Some((response.id, point, now));
                    }
                }
            }
            if response.dragged_by(egui::PointerButton::Primary)
                || response.drag_stopped_by(egui::PointerButton::Primary)
            {
                let (point, side) = location(pos);
                if let Some(selection) = &mut self.term.selection {
                    selection.update(point, side);
                }
            }
        }

        let copy_selection = preferences.copy_selection
            && (word_selection || response.drag_stopped_by(egui::PointerButton::Primary));
        let mut paste =
            preferences.right_click == RightClick::Paste && response.secondary_clicked();
        if preferences.right_click == RightClick::Menu {
            response.context_menu(|ui| {
                ui.set_min_width(164.0);
                if ui
                    .add_enabled(
                        self.term.selection.is_some(),
                        egui::Button::new("Copiar seleção"),
                    )
                    .clicked()
                {
                    if let Some(text) = self.term.selection_to_string() {
                        ui.ctx().copy_text(text);
                    }
                    ui.close();
                }
                if ui
                    .add_enabled(enabled, egui::Button::new("Colar"))
                    .clicked()
                {
                    paste = true;
                    response.request_focus();
                    ui.close();
                }
            });
        }
        if copy_selection && let Some(text) = self.term.selection_to_string() {
            ui.ctx().copy_text(text);
        }
        let mut output = Vec::new();
        if paste && enabled {
            response.request_focus();
            if let Ok(text) =
                arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text())
            {
                output.push(TerminalInput::Paste(text));
            }
        }
        self.has_focus = response.has_focus();
        if self.has_focus {
            if enabled {
                ui.memory_mut(|memory| {
                    memory.set_focus_lock_filter(
                        response.id,
                        egui::EventFilter {
                            tab: true,
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            escape: true,
                        },
                    );
                });
                let content = self.term.renderable_content();
                let cursor = content.cursor.point;
                let pos = rect.min
                    + Vec2::new(
                        cursor.column.0 as f32 * cell.x,
                        (cursor.line.0 + content.display_offset as i32) as f32 * cell.y,
                    );
                let transform = ui
                    .ctx()
                    .layer_transform_to_global(ui.layer_id())
                    .unwrap_or_default();
                let cursor_rect =
                    Rect::from_min_size(pos.clamp(rect.min, (rect.max - cell).max(rect.min)), cell);
                ui.ctx().output_mut(|output| {
                    output.ime = Some(egui::output::IMEOutput {
                        rect: transform * rect,
                        cursor_rect: transform * cursor_rect,
                    });
                });
            }
            let events = ui.input(|input| input.events.clone());
            let has_copy = events
                .iter()
                .any(|event| matches!(event, egui::Event::Copy));
            for event in terminal_events(events) {
                match event {
                    egui::Event::Copy => {
                        if let Some(text) = self.term.selection_to_string() {
                            ui.ctx().copy_text(text);
                        } else if enabled {
                            output.push(TerminalInput::Bytes(vec![3]));
                        }
                    }
                    egui::Event::Paste(text) if enabled => {
                        output.push(TerminalInput::Paste(text));
                    }
                    egui::Event::Cut if enabled => output.push(TerminalInput::Bytes(vec![24])),
                    egui::Event::Text(text) | egui::Event::Ime(egui::ImeEvent::Commit(text))
                        if enabled && !text.is_empty() =>
                    {
                        output.push(TerminalInput::Bytes(text.into_bytes()))
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if enabled => {
                        if has_copy && key == Key::C && modifiers.command {
                            continue;
                        }
                        output.push(TerminalInput::Key(key, modifiers));
                    }
                    _ => {}
                }
            }
        }
        if !output.is_empty() {
            self.term.scroll_display(Scroll::Bottom);
        }
        let bg = terminal_color(
            Color::Named(NamedColor::Background),
            self.term.renderable_content().colors,
            preferences.terminal_colors,
        );
        ui.painter().rect_filled(outer, 10.0, bg);
        self.paint(ui, rect, cell, &font, preferences, bg);
        if let Some(scrollbar) = scrollbar
            && self.term.grid().history_size() > 0
        {
            let thumb = self.scrollbar_thumb(track);
            let fg = terminal_color(
                Color::Named(NamedColor::Foreground),
                self.term.colors(),
                preferences.terminal_colors,
            );
            let painter = ui.painter().with_clip_rect(track);
            painter.rect_filled(
                track.shrink2(Vec2::new(3.0, 0.0)),
                3.0,
                bg.lerp_to_gamma(fg, 0.13),
            );
            painter.rect_filled(
                thumb.shrink2(Vec2::new(3.0, 0.0)),
                3.0,
                bg.lerp_to_gamma(
                    fg,
                    if scrollbar.hovered() || scrollbar.dragged() {
                        0.75
                    } else {
                        0.53
                    },
                ),
            );
            let painter = ui.painter().with_clip_rect(bar);
            for (lines, arrow) in arrows.iter().flatten() {
                let center = arrow.rect.center();
                let dy = (arrow.rect.height() / 4.0).min(1.5) * *lines as f32;
                painter.add(egui::Shape::line(
                    vec![
                        center + Vec2::new(-3.0, dy),
                        center - Vec2::new(0.0, dy),
                        center + Vec2::new(3.0, dy),
                    ],
                    egui::Stroke::new(
                        1.0_f32,
                        bg.lerp_to_gamma(fg, if arrow.hovered() { 0.85 } else { 0.62 }),
                    ),
                ));
            }
        }
        output
    }

    fn scrollbar_thumb(&self, track: Rect) -> Rect {
        let grid = self.term.grid();
        let history = grid.history_size();
        let height = (track.height() * grid.screen_lines() as f32 / grid.total_lines() as f32)
            .max(SCROLLBAR_MIN_THUMB_HEIGHT)
            .min(track.height());
        let fraction = 1.0 - grid.display_offset() as f32 / history.max(1) as f32;
        let top = track.top() + (track.height() - height) * fraction;
        Rect::from_min_size(
            Pos2::new(track.left(), top),
            Vec2::new(track.width(), height),
        )
    }

    fn scrollbar_input(&mut self, response: &egui::Response) {
        let track = response.rect;
        let thumb = self.scrollbar_thumb(track);
        let primary = egui::PointerButton::Primary;
        if let Some(pos) = response.interact_pointer_pos() {
            if response.drag_started_by(primary) {
                let origin = response
                    .ctx
                    .input(|input| input.pointer.press_origin())
                    .unwrap_or(pos);
                self.scrollbar_grab = thumb.contains(origin).then_some(origin.y - thumb.top());
            }
            if let Some(grab) = self.scrollbar_grab
                && (response.dragged_by(primary) || response.drag_stopped_by(primary))
                && track.height() > thumb.height()
            {
                let fraction = ((pos.y - grab - track.top()) / (track.height() - thumb.height()))
                    .clamp(0.0, 1.0);
                let grid = self.term.grid();
                let target = ((1.0 - fraction) * grid.history_size() as f32).round() as i32;
                self.term
                    .scroll_display(Scroll::Delta(target - grid.display_offset() as i32));
            } else if response.clicked_by(primary) {
                if pos.y < thumb.top() {
                    self.term.scroll_display(Scroll::PageUp);
                } else if pos.y > thumb.bottom() {
                    self.term.scroll_display(Scroll::PageDown);
                }
            }
        }
        if !response.dragged_by(primary) {
            self.scrollbar_grab = None;
        }
    }

    fn paint(
        &self,
        ui: &egui::Ui,
        rect: Rect,
        cell: Vec2,
        font: &FontId,
        preferences: Preferences,
        default_bg: Color32,
    ) {
        let content = self.term.renderable_content();
        let painter = ui.painter().with_clip_rect(rect);
        let color = |value| terminal_color(value, content.colors, preferences.terminal_colors);
        let bold = FontId::new(
            font.size,
            egui::FontFamily::Name("JetBrains Mono Bold".into()),
        );
        let mut foreground = Vec::new();
        for item in content.display_iter {
            let row = item.point.line.0 + content.display_offset as i32;
            let pos =
                rect.min + Vec2::new(item.point.column.0 as f32 * cell.x, row as f32 * cell.y);
            let (mut fg, mut bg) = (color(item.fg), color(item.bg));
            if item.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if content
                .selection
                .is_some_and(|selection| selection.contains(item.point))
            {
                fg = Color32::WHITE;
                bg = Color32::from_rgb(44, 74, 121);
            }
            let cell_rect = Rect::from_min_size(pos, cell);
            if bg != default_bg {
                painter.rect_filled(cell_rect, 0.0, bg);
            }
            if content.cursor.point == item.point && content.cursor.shape != CursorShape::Hidden {
                let cursor = color(Color::Named(NamedColor::Cursor));
                match (self.has_focus, content.cursor.shape) {
                    (true, CursorShape::Block) => {
                        painter.rect_filled(cell_rect, 0.0, cursor);
                        fg = bg;
                    }
                    (true, CursorShape::Beam) => {
                        painter.rect_filled(
                            Rect::from_min_size(pos, Vec2::new(2.0, cell.y)),
                            0.0,
                            cursor,
                        );
                    }
                    (true, CursorShape::Underline) => {
                        painter.rect_filled(
                            Rect::from_min_size(
                                cell_rect.left_bottom() - Vec2::new(0.0, 2.0),
                                Vec2::new(cell.x, 2.0),
                            ),
                            0.0,
                            cursor,
                        );
                    }
                    _ => {
                        painter.rect_stroke(
                            cell_rect,
                            0.0,
                            egui::Stroke::new(1.0_f32, cursor),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
            }
            if item.flags.intersects(
                Flags::HIDDEN | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
            ) {
                continue;
            }
            if item.c != ' ' || item.zerowidth().is_some() {
                let mut text = String::from(item.c);
                text.extend(item.zerowidth().unwrap_or_default());
                let font = if preferences.terminal_custom_font && item.flags.contains(Flags::BOLD) {
                    &bold
                } else {
                    font
                };
                let galley = painter.layout_no_wrap(text, font.clone(), fg);
                foreground.push(egui::Shape::galley(pos, galley, fg));
            }
            if item.flags.contains(Flags::UNDERLINE) {
                foreground.push(egui::Shape::line_segment(
                    [cell_rect.left_bottom(), cell_rect.right_bottom()],
                    egui::Stroke::new(1.0_f32, fg),
                ));
            }
        }
        painter.extend(foreground);
    }
}

fn plain_text_character(character: char) -> bool {
    character == '\n' || character == '\t' || !character.is_control()
}

fn terminal_color(value: Color, colors: &Colors, scheme: TerminalColors) -> Color32 {
    let rgb = match value {
        Color::Spec(rgb) => rgb,
        Color::Named(name) => palette_color(name as usize, colors, scheme),
        Color::Indexed(index) => palette_color(index as usize, colors, scheme),
    };
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
}

fn palette_color(index: usize, colors: &Colors, scheme: TerminalColors) -> Rgb {
    colors[index].unwrap_or_else(|| {
        if scheme == TerminalColors::Light {
            match index {
                i if i == NamedColor::Background as usize => {
                    return Rgb {
                        r: 0xf4,
                        g: 0xf7,
                        b: 0xfd,
                    };
                }
                i if [
                    NamedColor::Foreground,
                    NamedColor::BrightForeground,
                    NamedColor::Cursor,
                ]
                .iter()
                .any(|name| *name as usize == i) =>
                {
                    return Rgb {
                        r: 0x17,
                        g: 0x23,
                        b: 0x3b,
                    };
                }
                _ => {}
            }
        }
        fallback_color(index)
    })
}

fn fallback_color(index: usize) -> Rgb {
    let ansi = [
        (0, 0, 0),
        (205, 49, 49),
        (13, 188, 121),
        (229, 229, 16),
        (36, 114, 200),
        (188, 63, 188),
        (17, 168, 205),
        (229, 229, 229),
        (102, 102, 102),
        (241, 76, 76),
        (35, 209, 139),
        (245, 245, 67),
        (59, 142, 234),
        (214, 112, 214),
        (41, 184, 219),
        (255, 255, 255),
    ];
    let (r, g, b) = match index {
        0..=15 => ansi[index],
        16..=231 => {
            let index = index - 16;
            let v = [0, 95, 135, 175, 215, 255];
            (v[index / 36], v[index / 6 % 6], v[index % 6])
        }
        232..=255 => {
            let v = 8 + (index - 232) as u8 * 10;
            (v, v, v)
        }
        257 | 268 => (20, 21, 26),
        259..=266 => ansi[index - 259],
        _ => (230, 231, 236),
    };
    Rgb { r, g, b }
}

fn paste_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let safe: String = text
            .chars()
            .filter(|c| !matches!(c, '\x1b' | '\x03'))
            .collect();
        format!("\x1b[200~{safe}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

fn zoom_modifier(modifiers: Modifiers) -> bool {
    modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd
}

fn terminal_events(events: Vec<egui::Event>) -> impl Iterator<Item = egui::Event> {
    let mut events = events.into_iter().peekable();
    std::iter::from_fn(move || {
        let event = events.next()?;
        if let egui::Event::Key {
            key,
            physical_key,
            pressed: true,
            modifiers,
            ..
        } = &event
            && modifiers.alt
            && !modifiers.ctrl
            && !modifiers.command
        {
            if matches!(events.peek(), Some(egui::Event::Text(text)) if !text.is_empty())
                && let Some(egui::Event::Text(mut text)) = events.next()
            {
                text.insert(0, '\x1b');
                return Some(egui::Event::Text(text));
            }
            if *key == Key::Backtick
                && *physical_key == Some(Key::Backtick)
                && !modifiers.shift
                && !matches!(events.peek(), Some(egui::Event::Ime(_)))
            {
                return Some(egui::Event::Text("\x1b`".into()));
            }
        }
        Some(event)
    })
}

fn key_bytes(key: Key, modifiers: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    let code = if modifiers.ctrl
        && let [c @ b'A'..=b'Z'] = key.name().as_bytes()
    {
        vec![c - b'A' + 1]
    } else {
        let text = match key {
            Key::Enter => "\r",
            Key::Backspace => "\x7f",
            Key::Escape => "\x1b",
            Key::Tab if modifiers.shift => "\x1b[Z",
            Key::Tab => "\t",
            Key::Insert => "\x1b[2~",
            Key::Delete => "\x1b[3~",
            Key::PageUp => "\x1b[5~",
            Key::PageDown => "\x1b[6~",
            Key::F1 => "\x1bOP",
            Key::F2 => "\x1bOQ",
            Key::F3 => "\x1bOR",
            Key::F4 => "\x1bOS",
            Key::F5 => "\x1b[15~",
            Key::F6 => "\x1b[17~",
            Key::F7 => "\x1b[18~",
            Key::F8 => "\x1b[19~",
            Key::F9 => "\x1b[20~",
            Key::F10 => "\x1b[21~",
            Key::F11 => "\x1b[23~",
            Key::F12 => "\x1b[24~",
            Key::ArrowUp
            | Key::ArrowDown
            | Key::ArrowRight
            | Key::ArrowLeft
            | Key::Home
            | Key::End => {
                let end = match key {
                    Key::ArrowUp => 'A',
                    Key::ArrowDown => 'B',
                    Key::ArrowRight => 'C',
                    Key::ArrowLeft => 'D',
                    Key::Home => 'H',
                    _ => 'F',
                };
                let modifier = 1
                    + u8::from(modifiers.shift)
                    + 2 * u8::from(modifiers.alt)
                    + 4 * u8::from(modifiers.ctrl);
                return Some(
                    if modifier != 1 {
                        format!("\x1b[1;{modifier}{end}")
                    } else if mode.contains(TermMode::APP_CURSOR) {
                        format!("\x1bO{end}")
                    } else {
                        format!("\x1b[{end}")
                    }
                    .into_bytes(),
                );
            }
            _ => return None,
        };
        text.as_bytes().to_vec()
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_expands_terminal_tab_stops_to_spaces() {
        let mut terminal = Terminal::default();
        terminal.advance(b"\x1b[6G\x1bH\rA\tB\tC", TerminalColors::Dark);
        for scope in [ExportScope::Screen, ExportScope::History] {
            assert_eq!(terminal.export_text(scope).as_deref(), Some("A    B  C"));
        }
    }

    #[test]
    fn exports_only_text_from_the_requested_terminal_range() {
        let mut terminal = Terminal::default();
        terminal.restore_size(Size {
            cols: 8,
            rows: 2,
            ..Size::default()
        });
        terminal.advance(
            "antigo\r\n\x1b[31m界e\u{301}\x1b[0m\r\n0123456789".as_bytes(),
            TerminalColors::Dark,
        );
        assert_eq!(
            terminal.export_text(ExportScope::History).as_deref(),
            Some("antigo\n界e\u{301}\n0123456789")
        );
        assert_eq!(
            terminal.export_text(ExportScope::Screen).as_deref(),
            Some("0123456789")
        );
        terminal.term.scroll_display(Scroll::Top);
        assert_eq!(
            terminal.export_text(ExportScope::Screen).as_deref(),
            Some("antigo\n界e\u{301}")
        );
        assert_eq!(terminal.export_text(ExportScope::Selection), None);
        terminal.term.selection = Some(Selection::new(
            SelectionType::Semantic,
            Point::new(Line(-1), Column(0)),
            Side::Left,
        ));
        assert_eq!(
            terminal.export_text(ExportScope::Selection).as_deref(),
            Some("界e\u{301}")
        );
    }

    fn selection_after_two_clicks(
        text: &str,
        positions: [Pos2; 2],
    ) -> (Option<String>, Vec<egui::OutputCommand>) {
        let ctx = egui::Context::default();
        let mut terminal = Terminal::default();
        terminal.advance(text.as_bytes(), TerminalColors::Dark);
        let mut output = None;
        for (index, pos) in [None, Some(positions[0]), Some(positions[1])]
            .into_iter()
            .enumerate()
        {
            output = Some(ctx.run(
                egui::RawInput {
                    time: Some(index as f64 * 0.1),
                    events: pos.map_or_else(Vec::new, |pos| {
                        [true, false]
                            .map(|pressed| egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: Modifiers::NONE,
                            })
                            .into()
                    }),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.allocate_space(Vec2::new(100.0, 32.0));
                        terminal.show_input(
                            ui,
                            false,
                            true,
                            Preferences {
                                copy_selection: true,
                                terminal_custom_font: false,
                                ..Preferences::default()
                            },
                        );
                    });
                },
            ));
        }
        (
            terminal.term.selection_to_string(),
            output.unwrap().platform_output.commands,
        )
    }

    #[test]
    fn word_selection_requires_two_clicks_on_the_same_terminal_cell() {
        let target = Pos2::new(36.0, 59.0);
        for first in [Pos2::new(36.0, 16.0), Pos2::new(100.0, 59.0)] {
            let (selection, commands) =
                selection_after_two_clicks("gateway servidor", [first, target]);
            assert_eq!(selection, None);
            assert!(
                !commands
                    .iter()
                    .any(|command| matches!(command, egui::OutputCommand::CopyText(_)))
            );
        }
    }

    #[test]
    fn double_click_on_a_separator_does_not_select_or_copy_neighboring_words() {
        let pos = Pos2::new(35.0, 59.0);
        for text in ["a b", "a,b"] {
            let (selection, commands) = selection_after_two_clicks(text, [pos, pos]);
            assert_eq!(selection, None);
            assert!(
                !commands
                    .iter()
                    .any(|command| matches!(command, egui::OutputCommand::CopyText(_)))
            );
        }
    }

    #[test]
    fn double_click_ignores_an_orphaned_wide_spacer_at_the_bottom() {
        let ctx = egui::Context::default();
        let mut terminal = Terminal::default();
        let preferences = Preferences {
            terminal_custom_font: false,
            copy_selection: true,
            ..Preferences::default()
        };
        let draw = |terminal: &mut Terminal, time, events| {
            let mut last_cell = Pos2::ZERO;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 400.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let origin = ui.available_rect_before_wrap().min + Vec2::splat(PADDING);
                        terminal.show_input(ui, false, true, preferences);
                        let font = terminal.font(preferences);
                        let cell = ui.fonts_mut(|fonts| {
                            Vec2::new(fonts.glyph_width(&font, 'M'), fonts.row_height(&font))
                        });
                        last_cell = origin
                            + cell
                                * Vec2::new(
                                    terminal.size.cols as f32 - 0.5,
                                    terminal.size.rows as f32 - 0.5,
                                );
                    });
                },
            );
            (last_cell, output.platform_output.commands)
        };
        let (pos, _) = draw(&mut terminal, 0.0, vec![]);
        let sequence = format!(
            "\x1b[{};{}H界\x1b[H\x1b[L",
            terminal.size.rows - 1,
            terminal.size.cols
        );
        terminal.advance(sequence.as_bytes(), preferences.terminal_colors);
        let grid = terminal.term.grid();
        let point = Point::new(grid.bottommost_line(), grid.last_column());
        assert!(grid[point].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
        let click = || {
            [true, false]
                .map(|pressed| egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: Modifiers::NONE,
                })
                .into()
        };
        draw(&mut terminal, 0.1, click());
        let (_, commands) = draw(&mut terminal, 0.2, click());
        assert!(terminal.term.selection.is_none());
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, egui::OutputCommand::CopyText(_)))
        );
    }

    #[test]
    fn double_click_selects_a_semantic_word_and_respects_copy_preference() {
        for copy_selection in [false, true] {
            let ctx = egui::Context::default();
            let mut terminal = Terminal::default();
            terminal
                .parser
                .advance(&mut terminal.term, "um,servidor-01,dois".as_bytes());
            let preferences = Preferences {
                copy_selection,
                terminal_custom_font: false,
                ..Preferences::default()
            };
            let mut draw = |time, click| {
                let output = ctx.run(
                    egui::RawInput {
                        time: Some(time),
                        events: click,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            terminal.show_input(ui, false, true, preferences);
                        });
                    },
                );
                (
                    terminal.term.selection_to_string(),
                    output.platform_output.commands,
                )
            };
            draw(0.0, vec![]);
            let pos = egui::pos2(69.0, 29.0);
            let click = || {
                [true, false]
                    .map(|pressed| egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    })
                    .into()
            };
            assert_eq!(draw(0.1, click()).0, None);
            let (word, commands) = draw(0.2, click());
            assert_eq!(word.as_deref(), Some("servidor-01"));
            assert_eq!(
                commands.contains(&egui::OutputCommand::CopyText("servidor-01".into())),
                copy_selection
            );
            assert_eq!(draw(1.0, click()).0, None);
        }
    }

    #[test]
    fn scrollbar_pages_and_drags_one_terminal_without_moving_its_neighbor() {
        let ctx = egui::Context::default();
        let mut terminals = [Terminal::default(), Terminal::default()];
        let preferences = Preferences {
            terminal_custom_font: false,
            ..Preferences::default()
        };
        for terminal in &mut terminals {
            terminal.advance(
                b"history\r\n".repeat(150).as_slice(),
                preferences.terminal_colors,
            );
        }
        let mut draw = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 400.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.columns(2, |columns| {
                            for (terminal, ui) in terminals.iter_mut().zip(columns) {
                                terminal.show_input(ui, false, true, preferences);
                            }
                        });
                    });
                },
            );
            let offsets = terminals
                .each_ref()
                .map(|terminal| terminal.term.grid().display_offset());
            (
                offsets,
                terminals[0].size.rows as usize,
                terminals[0].term.grid().history_size(),
            )
        };
        let event = |y, pressed| egui::Event::PointerButton {
            pos: Pos2::new(284.0, y),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let (offsets, page, history) = draw(vec![]);
        assert_eq!(offsets, [0, 0]);
        assert_eq!(
            draw(vec![event(100.0, true), event(100.0, false)]).0,
            [page, 0]
        );
        draw(vec![event(315.0, true)]);
        assert_eq!(
            draw(vec![egui::Event::PointerMoved(Pos2::new(284.0, 12.0))]).0,
            [history, 0]
        );
        assert_eq!(draw(vec![event(12.0, false)]).0, [history, 0]);
        assert!(terminals[0].term.selection.is_none());
    }

    #[test]
    fn compact_multi_exec_scrollbar_still_pages_and_drags() {
        let ctx = egui::Context::default();
        let mut terminal = Terminal::default();
        let preferences = Preferences {
            terminal_custom_font: false,
            ..Preferences::default()
        };
        terminal.advance(&b"history\r\n".repeat(150), preferences.terminal_colors);
        let mut draw = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 54.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        terminal.show_multi_exec(ui, false, true, preferences);
                    });
                },
            );
            let id = terminal.focus_id.unwrap();
            let bar = ctx.read_response(id.with("scrollback")).unwrap().rect;
            (
                id,
                bar,
                terminal.scrollbar_thumb(bar),
                terminal.term.grid().display_offset(),
                terminal.term.grid().history_size(),
                terminal.term.grid().screen_lines(),
            )
        };
        let event = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let (id, bar, thumb, offset, history, screen_lines) = draw(vec![]);
        assert_eq!(offset, 0);
        assert!(
            ctx.read_response(id.with(("scrollback-arrow", 1)))
                .is_none()
        );
        assert!(bar.height() > thumb.height());
        let page = Pos2::new(bar.center().x, bar.top() + 1.0);
        let (_, _, thumb, offset, _, _) = draw(vec![event(page, true), event(page, false)]);
        assert_eq!(offset, screen_lines);
        draw(vec![event(thumb.center(), true)]);
        assert_eq!(draw(vec![egui::Event::PointerMoved(page)]).3, history);
        assert_eq!(draw(vec![event(page, false)]).3, history);
    }

    #[test]
    fn scrollbar_click_preserves_terminal_keyboard_input() {
        let ctx = egui::Context::default();
        let mut terminal = Terminal::default();
        terminal.advance(&b"history\r\n".repeat(100), TerminalColors::Dark);
        let preferences = Preferences {
            terminal_custom_font: false,
            ..Preferences::default()
        };
        let mut draw = |events| {
            let mut input = Vec::new();
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 400.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        input = terminal.show_input(ui, false, true, preferences);
                    });
                },
            );
            (terminal.has_focus, input)
        };
        let click = |pos: Pos2| {
            [true, false].map(|pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            })
        };
        draw(vec![]);
        assert!(draw(click(Pos2::new(100.0, 100.0)).into()).0);
        let mut events = click(Pos2::new(284.0, 100.0)).to_vec();
        events.push(egui::Event::Text("x".into()));
        let (focused, input) = draw(events);
        assert!(focused);
        assert!(matches!(input.as_slice(), [TerminalInput::Bytes(bytes)] if bytes == b"x"));
    }

    #[test]
    fn scrollbar_arrows_move_only_their_viewport_one_line_and_keep_keyboard_focus() {
        let ctx = egui::Context::default();
        let mut terminals = [Terminal::default(), Terminal::default()];
        let preferences = Preferences {
            terminal_custom_font: false,
            ..Preferences::default()
        };
        let mut draw = |events, history| {
            if history {
                for terminal in &mut terminals {
                    terminal.advance(&b"history\r\n".repeat(40), preferences.terminal_colors);
                }
            }
            let mut inputs = [Vec::new(), Vec::new()];
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 400.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.columns(2, |columns| {
                            for ((terminal, input), ui) in
                                terminals.iter_mut().zip(&mut inputs).zip(columns)
                            {
                                *input = terminal.show_input(ui, false, true, preferences);
                            }
                        });
                    });
                },
            );
            (
                terminals
                    .each_ref()
                    .map(|terminal| terminal.term.grid().display_offset()),
                terminals[0].term.grid().history_size(),
                terminals[0].focus_id.unwrap(),
                inputs,
            )
        };
        let click = |y| {
            [true, false]
                .map(|pressed| egui::Event::PointerButton {
                    pos: Pos2::new(284.0, y),
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                })
                .to_vec()
        };
        let (_, history, terminal_id, _) = draw(vec![], false);
        let up = terminal_id.with(("scrollback-arrow", 1));
        assert_eq!(history, 0);
        assert!(ctx.read_response(up).is_none());
        assert_eq!(draw(click(16.0), false).0, [0, 0]);
        draw(vec![], true);
        let (_, history, _, _) = draw(vec![], false);
        let up = ctx.read_response(up).unwrap();
        let down = ctx
            .read_response(terminal_id.with(("scrollback-arrow", -1)))
            .unwrap();
        assert!(!up.sense.is_focusable());
        assert!(!down.sense.is_focusable());
        let (up, down) = (up.rect.center().y, down.rect.center().y);
        for (y, expected) in [(down, 0), (up, 1), (up, 2), (down, 1), (down, 0)] {
            let (offsets, _, _, inputs) = draw(click(y), false);
            assert_eq!(offsets, [expected, 0]);
            assert!(inputs.iter().all(Vec::is_empty));
            assert_eq!(ctx.memory(|memory| memory.focused()), Some(terminal_id));
        }
        for expected in (1..=history).chain([history]) {
            let (offsets, _, _, inputs) = draw(click(up), false);
            assert_eq!(offsets, [expected, 0]);
            assert!(inputs.iter().all(Vec::is_empty));
        }
        let (_, _, _, [input, neighbor]) = draw(vec![egui::Event::Text("x".into())], false);
        assert!(matches!(input.as_slice(), [TerminalInput::Bytes(bytes)] if bytes == b"x"));
        assert!(neighbor.is_empty());
        let (_, _, _, [input, neighbor]) = draw(
            vec![egui::Event::Key {
                key: Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            false,
        );
        assert!(matches!(
            input.as_slice(),
            [TerminalInput::Key(Key::Tab, Modifiers::NONE)]
        ));
        assert!(neighbor.is_empty());
        assert_eq!(ctx.memory(|memory| memory.focused()), Some(terminal_id));
    }

    #[test]
    fn terminal_size_stays_fixed_when_scrollback_visibility_changes() {
        let ctx = egui::Context::default();
        let mut terminal = Terminal::default();
        let preferences = Preferences {
            terminal_custom_font: false,
            ..Preferences::default()
        };
        let mut draw = |width, bytes: &[u8]| {
            terminal.advance(bytes, preferences.terminal_colors);
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 400.0))),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        terminal.show_input(ui, false, true, preferences);
                    });
                },
            );
            (
                terminal.size.cols,
                terminal.size.rows,
                terminal.size.width,
                terminal.size.height,
            )
        };
        let history = b"history\r\n".repeat(100);
        for width in 296_u16..308 {
            let width = f32::from(width);
            let size = draw(width, b"\x1b[?1049h");
            assert_eq!(draw(width, b"\x1b[?1049l"), size);
            assert_eq!(draw(width, &history), size);
            assert_eq!(draw(width, b"\x1b[?1049h"), size);
            assert_eq!(draw(width, b"\x1b[?1049l"), size);
        }
    }

    #[test]
    fn scrollback_stays_on_the_same_lines_when_output_arrives_and_survives_alt_screen() {
        let mut terminal = Terminal::default();
        let scheme = TerminalColors::Dark;
        terminal.advance(b"history\r\n".repeat(100).as_slice(), scheme);
        assert_eq!(terminal.term.grid().display_offset(), 0);
        terminal.term.scroll_display(Scroll::Delta(10));
        terminal.advance(b"next line\r\n", scheme);
        assert_eq!(terminal.term.grid().display_offset(), 11);
        terminal.advance(b"\x1b[?1049h", scheme);
        assert!(terminal.term.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(terminal.term.grid().history_size(), 0);
        terminal.advance(b"\x1b[?1049l", scheme);
        assert_eq!(terminal.term.grid().display_offset(), 11);
    }

    #[test]
    fn terminal_scroll_consumes_the_grid_scroll_delta() {
        let ctx = egui::Context::default();
        let mut terminal = Terminal::default();
        let mut frame = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        terminal.show_input(
                            ui,
                            false,
                            true,
                            Preferences {
                                terminal_custom_font: false,
                                ..Preferences::default()
                            },
                        );
                    });
                },
            );
        };
        let pointer = egui::Event::PointerMoved(egui::pos2(60.0, 60.0));
        frame(vec![pointer.clone()]);
        frame(vec![
            pointer,
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -4.0),
                modifiers: Modifiers::NONE,
            },
        ]);
        assert_eq!(ctx.input(|input| input.smooth_scroll_delta.y), 0.0);
    }

    #[test]
    fn multi_exec_zoom_resizes_only_the_focused_terminal() {
        check_multi_exec_zoom(230.0);
    }

    #[test]
    fn compact_multi_exec_zoom_takes_effect_without_leaving_the_grid() {
        check_multi_exec_zoom(40.0);
        check_multi_exec_zoom(12.0);
    }

    #[test]
    fn compact_multi_exec_wheel_zoom_does_not_shrink_at_the_height_limit() {
        let ctx = egui::Context::default();
        crate::design::install(&ctx);
        let preferences = Preferences {
            terminal_custom_font: false,
            ..Preferences::default()
        };
        let mut terminal = Terminal::default();
        terminal.advance(b"Q", preferences.terminal_colors);
        let mut draw = |events| {
            let frame = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(350.0, 12.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                terminal.show_multi_exec(ui, false, true, preferences);
                            },
                        );
                    });
                },
            );
            frame
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == "Q" => {
                        Some(text.galley.job.sections[0].format.font_id.size)
                    }
                    _ => None,
                })
                .unwrap()
        };
        let initial = draw(vec![egui::Event::PointerMoved(egui::pos2(30.0, 12.0))]);
        let mut previous = initial;
        for _ in 0..64 {
            let size = draw(vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 3.0),
                modifiers: Modifiers::CTRL | Modifiers::COMMAND,
            }]);
            assert!(
                size >= previous,
                "zoom-in shrank the font: {previous} to {size}"
            );
            previous = size;
        }
        assert!(previous > initial);
        assert!(previous < initial + 8.0);
        assert_eq!(terminal.zoom_size, Some(22.0));
    }

    fn check_multi_exec_zoom(tile_height: f32) {
        let ctx = egui::Context::default();
        crate::design::install(&ctx);
        let mut terminals = [Terminal::default(), Terminal::default()];
        let preferences = Preferences {
            terminal_custom_font: false,
            ..Preferences::default()
        };
        let mut draw = |events, focus| {
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            for (index, terminal) in terminals.iter_mut().enumerate() {
                                ui.push_id(index, |ui| {
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(350.0, tile_height),
                                        egui::Layout::top_down(egui::Align::Min),
                                        |ui| {
                                            let input = terminal.show_multi_exec(
                                                ui,
                                                focus == Some(index),
                                                true,
                                                preferences,
                                            );
                                            assert!(input.is_empty());
                                        },
                                    );
                                });
                            }
                        });
                    });
                },
            );
            terminals.each_ref().map(|terminal| terminal.size.cols)
        };
        let before = draw(vec![], Some(1));
        let key = |key| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::CTRL | Modifiers::COMMAND,
        };
        let zoomed = draw(vec![key(Key::Equals)], None);
        assert_eq!(zoomed[0], before[0]);
        assert!(zoomed[1] < before[1]);
        assert_eq!(draw(vec![key(Key::Num0)], None), before);
        assert_eq!(ctx.zoom_factor(), 1.0);
    }

    #[test]
    fn multi_exec_encodes_input_for_each_pty_without_broadcasting_its_replies() {
        let plain = Terminal::default();
        let mut app = Terminal::default();
        let scheme = Preferences::default().terminal_colors;
        assert_eq!(
            app.advance(b"\x1b[?1h\x1b[?2004h\x1b[5n", scheme),
            [b"\x1b[0n"]
        );
        let input = [
            TerminalInput::Bytes("á".as_bytes().to_vec()),
            TerminalInput::Key(Key::ArrowUp, Modifiers::NONE),
            TerminalInput::Paste("one\ntwo".into()),
        ];
        let plain: Vec<_> = plain.encode_input(&input).collect();
        let app: Vec<_> = app.encode_input(&input).collect();
        assert_eq!(plain, ["á".as_bytes(), b"\x1b[A", b"one\rtwo"]);
        assert_eq!(
            app,
            ["á".as_bytes(), b"\x1bOA", b"\x1b[200~one\ntwo\x1b[201~"]
        );
    }

    #[test]
    fn light_terminal_changes_defaults_not_remote_colors() {
        let mut colors = Colors::default();
        let bg = Color::Named(NamedColor::Background);
        assert_ne!(
            terminal_color(bg, &colors, TerminalColors::Dark),
            terminal_color(bg, &colors, TerminalColors::Light),
        );
        colors[NamedColor::Background] = Some(Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(
            terminal_color(bg, &colors, TerminalColors::Light),
            Color32::from_rgb(1, 2, 3)
        );
    }

    #[test]
    fn default_color_queries_report_the_light_terminal_palette() {
        let mut term = Terminal::default();
        let queries = b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07";
        assert_eq!(
            term.advance(queries, TerminalColors::Dark)[1],
            b"\x1b]11;rgb:1414/1515/1a1a\x07"
        );
        let replies = term.advance(queries, TerminalColors::Light);
        assert_eq!(
            replies,
            [
                b"\x1b]10;rgb:1717/2323/3b3b\x07".to_vec(),
                b"\x1b]11;rgb:f4f4/f7f7/fdfd\x07".to_vec(),
                b"\x1b]12;rgb:1717/2323/3b3b\x07".to_vec(),
            ],
        );
        assert_eq!(
            term.advance(b"\x1b]11;#010203\x07\x1b]11;?\x07", TerminalColors::Light),
            [b"\x1b]11;rgb:0101/0202/0303\x07"]
        );
    }

    fn sent_input(events: Vec<egui::Event>) -> Vec<Vec<u8>> {
        sent_input_to(&mut Terminal::default(), events)
    }

    fn sent_input_to(terminal: &mut Terminal, events: Vec<egui::Event>) -> Vec<Vec<u8>> {
        let ctx = egui::Context::default();
        let mut sent = Vec::new();
        let _ = ctx.run(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    sent = terminal.show(
                        ui,
                        true,
                        true,
                        true,
                        false,
                        Preferences {
                            terminal_custom_font: false,
                            ..Preferences::default()
                        },
                    );
                });
            },
        );
        sent
    }

    #[test]
    fn clipboard_paste_follows_remote_bracketed_paste_mode() {
        let mut terminal = Terminal::default();
        let paste = |term: &mut Terminal| {
            sent_input_to(term, vec![egui::Event::Paste("echo hello\nworld".into())])
        };
        let plain = [b"echo hello\rworld".to_vec()];
        let bracketed = [b"\x1b[200~echo hello\nworld\x1b[201~".to_vec()];
        assert_eq!(paste(&mut terminal), plain);
        terminal.advance(b"\x1b[?20", TerminalColors::Dark);
        assert_eq!(paste(&mut terminal), plain);
        terminal.advance(b"04h", TerminalColors::Dark);
        assert_eq!(paste(&mut terminal), bracketed);
        terminal.advance(b"\x1b[?2004l", TerminalColors::Dark);
        assert_eq!(paste(&mut terminal), plain);
        terminal.advance(b"\x1b[?2004h", TerminalColors::Dark);
        terminal.reset_for_connection();
        assert_eq!(paste(&mut terminal), plain);
    }

    #[test]
    fn retaining_history_resets_remote_modes_and_discards_the_alternate_screen() {
        let mut terminal = Terminal::default();
        let scheme = TerminalColors::Dark;
        terminal.advance(
            b"old prompt\r\n\x1b[?2004h\x1b[?1049hfull-screen editor\x1b[",
            scheme,
        );

        terminal.reset_preserving_history();

        assert_eq!(*terminal.term.mode(), TermMode::default());
        assert!(terminal.advance(b"new prompt", scheme).is_empty());
        assert_eq!(
            terminal.export_text(ExportScope::History).as_deref(),
            Some("old prompt\nnew prompt")
        );
    }

    #[test]
    fn retaining_history_respects_the_normal_scrollback_limit() {
        let mut terminal = Terminal::default();
        let scheme = TerminalColors::Dark;
        let cap = alacritty_terminal::term::Config::default().scrolling_history;
        terminal.advance(b"first session\r\n", scheme);
        for _ in 0..2 {
            terminal.advance(&b"output\r\n".repeat(cap / 2 + 1), scheme);
            terminal.reset_preserving_history();
            assert!(terminal.term.grid().history_size() <= cap);
        }
        terminal.advance(b"latest prompt", scheme);
        let history = terminal.export_text(ExportScope::History).unwrap();
        assert_eq!(terminal.term.grid().history_size(), cap);
        assert!(!history.contains("first session"));
        assert!(history.ends_with("latest prompt"));
    }

    #[test]
    fn zoom_shortcuts_change_only_the_terminal_grid_and_restore_the_default() {
        let ctx = egui::Context::default();
        let mut terminal = Terminal::default();
        let mut other = Terminal::default();
        let draw = |terminal: &mut Terminal, events, allow_input, default_size| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        assert!(
                            terminal
                                .show(
                                    ui,
                                    allow_input,
                                    true,
                                    allow_input,
                                    false,
                                    Preferences {
                                        terminal_size: default_size,
                                        terminal_custom_font: false,
                                        ..Preferences::default()
                                    },
                                )
                                .is_empty()
                        );
                    });
                },
            );
            let Size {
                cols,
                rows,
                width,
                height,
            } = terminal.size;
            (cols, rows, width, height)
        };
        let modifiers = Modifiers::CTRL | Modifiers::COMMAND;
        let key = |key| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        };
        let pointer = egui::Event::PointerMoved(egui::pos2(100.0, 100.0));
        let wheel = |delta| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, delta),
            modifiers,
        };
        let base = draw(&mut terminal, vec![pointer.clone()], true, 14);
        let larger = draw(&mut terminal, vec![key(Key::Equals)], true, 14);
        assert!(larger.0 < base.0 && larger.1 < base.1);
        assert_eq!(draw(&mut terminal, vec![key(Key::Minus)], true, 14), base);
        let smaller = draw(&mut terminal, vec![wheel(-2.0)], true, 14);
        assert!(smaller.0 > base.0 && smaller.1 > base.1);
        assert_eq!(draw(&mut terminal, vec![wheel(2.0)], true, 14), base);
        assert_eq!(ctx.zoom_factor(), 1.0);

        let larger = draw(&mut terminal, vec![key(Key::Plus)], true, 14);
        terminal.reset_for_connection();
        assert_eq!(draw(&mut terminal, vec![], true, 14), larger);
        assert_eq!(draw(&mut other, vec![], true, 14), base);
        assert_eq!(draw(&mut terminal, vec![wheel(3.0)], false, 14), larger);
        let reset = draw(&mut terminal, vec![key(Key::Num0)], true, 16);
        assert_eq!(reset, draw(&mut other, vec![], true, 16));
        assert_eq!(ctx.zoom_factor(), 1.0);
    }

    #[test]
    fn alt_grave_without_a_text_event_sends_meta_grave() {
        let press = |modifiers| egui::Event::Key {
            key: Key::Backtick,
            physical_key: Some(Key::Backtick),
            pressed: true,
            repeat: false,
            modifiers,
        };
        assert_eq!(sent_input(vec![press(Modifiers::ALT)]), [b"\x1b`".to_vec()]);
        assert_eq!(
            sent_input(vec![press(Modifiers::ALT), egui::Event::Text("²".into())]),
            ["\x1b²".as_bytes().to_vec()]
        );
        for modifiers in [
            Modifiers::NONE,
            Modifiers::ALT | Modifiers::CTRL,
            Modifiers::ALT | Modifiers::SHIFT,
        ] {
            assert!(sent_input(vec![press(modifiers)]).is_empty());
        }
    }

    #[test]
    fn meta_uses_the_layout_character_instead_of_the_physical_key() {
        let mut alt_shift = Modifiers::ALT;
        alt_shift.shift = true;
        for (key, modifiers, character) in [
            (Key::Num3, Modifiers::ALT, b'3'),
            (Key::Num5, alt_shift, b'%'),
        ] {
            assert_eq!(
                sent_input(vec![
                    egui::Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed: true,
                        repeat: false,
                        modifiers,
                    },
                    egui::Event::Text(char::from(character).to_string()),
                ]),
                [vec![0x1b, character]]
            );
        }
    }

    #[test]
    fn same_frame_primary_click_focuses_ssh_terminal() {
        let ctx = egui::Context::default();
        let mut terminal = Terminal::default();
        let mut draw = |input| {
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    terminal.show(
                        ui,
                        false,
                        true,
                        true,
                        false,
                        Preferences {
                            terminal_custom_font: false,
                            ..Preferences::default()
                        },
                    );
                });
            });
            terminal.has_focus
        };
        assert!(!draw(egui::RawInput::default()));
        assert!(draw(egui::RawInput {
            events: [true, false]
                .map(|pressed| egui::Event::PointerButton {
                    pos: egui::pos2(100.0, 100.0),
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                })
                .into(),
            ..Default::default()
        }));
    }

    #[test]
    fn focused_terminal_enables_ime_and_sends_only_committed_utf8() {
        let mut terminal = Terminal::default();
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![
                egui::Event::Ime(egui::ImeEvent::Enabled),
                egui::Event::Ime(egui::ImeEvent::Preedit("a".into())),
                egui::Event::Ime(egui::ImeEvent::Commit("çáã".into())),
            ],
            ..Default::default()
        };
        let mut sent = Vec::new();
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                sent = terminal.show(
                    ui,
                    true,
                    true,
                    true,
                    false,
                    Preferences {
                        terminal_custom_font: false,
                        ..Preferences::default()
                    },
                );
            });
        });
        assert!(output.platform_output.ime.is_some());
        assert_eq!(sent, ["çáã".as_bytes()]);
    }

    #[test]
    fn alt_key_marks_only_its_adjacent_text_as_meta() {
        let key = egui::Event::Key {
            key: Key::A,
            physical_key: Some(Key::A),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::ALT,
        };
        let text = egui::Event::Text("a".into());
        assert_eq!(
            sent_input(vec![key, text.clone(), text]),
            [b"\x1ba".to_vec(), b"a".to_vec()]
        );
    }

    #[test]
    fn honors_terminal_input_modes_and_filters_embedded_bracket_escape() {
        assert_eq!(
            key_bytes(Key::ArrowUp, Modifiers::NONE, TermMode::APP_CURSOR).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            key_bytes(Key::C, Modifiers::CTRL, TermMode::empty()).unwrap(),
            [3]
        );
        assert_eq!(
            paste_bytes("a\x1b[201~b", TermMode::BRACKETED_PASTE),
            b"\x1b[200~a[201~b\x1b[201~"
        );
    }

    #[test]
    fn readline_meta_numeric_argument_and_punctuation_do_not_duplicate_text() {
        for (key, byte) in [(Key::Num3, b'3'), (Key::Minus, b'-'), (Key::Period, b'.')] {
            let event = egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::ALT,
            };
            let text = egui::Event::Text(char::from(byte).to_string());
            assert_eq!(sent_input(vec![event, text]), [vec![0x1b, byte]]);
        }
    }

    #[test]
    fn parses_remote_output_and_replies_to_cursor_query_without_local_pty() {
        let mut term = Terminal::default();
        assert_eq!(
            term.advance(b"hello\x1b[6n", TerminalColors::Dark),
            [b"\x1b[1;6R"]
        );
        assert_eq!(
            term.term.grid()[Point::new(
                alacritty_terminal::index::Line(0),
                alacritty_terminal::index::Column(0)
            )]
            .c,
            'h'
        );
    }
}
