use std::{any::TypeId, ops::Range};

use eframe::egui::{
    self, TextBuffer,
    util::undoer::{Settings, Undoer},
};
use zeroize::Zeroizing;

pub fn password_field(
    ui: &mut egui::Ui,
    password: &mut Zeroizing<String>,
    hint: &str,
) -> egui::Response {
    let id = ui.next_auto_id().with("password");
    let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    state.set_undoer(Undoer::with_settings(Settings {
        max_undos: 0,
        ..Settings::default()
    }));
    egui::TextEdit::store_state(ui.ctx(), id, state);
    let mut buffer = SecretBuffer {
        mask: "*".repeat(password.chars().count()),
        password,
    };
    ui.add(
        crate::design::input(egui::TextEdit::singleline(&mut buffer))
            .id(id)
            .password(true)
            .hint_text(hint)
            .char_limit(1024),
    )
    .on_hover_text("Desfazer e refazer não estão disponíveis em campos de senha.")
}

struct SecretBuffer<'a> {
    mask: String,
    password: &'a mut Zeroizing<String>,
}

impl TextBuffer for SecretBuffer<'_> {
    fn type_id(&self) -> TypeId {
        TypeId::of::<SecretBuffer<'static>>()
    }

    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        &self.mask
    }

    fn insert_text(&mut self, text: &str, char_index: usize) -> usize {
        let index = self.byte_index(char_index);
        let count = text.chars().count();
        let mut updated = Zeroizing::new(String::with_capacity(self.password.len() + text.len()));
        updated.push_str(&self.password[..index]);
        updated.push_str(text);
        updated.push_str(&self.password[index..]);
        *self.password = updated;
        self.mask
            .insert_str(char_index.min(self.mask.len()), &"*".repeat(count));
        count
    }

    fn delete_char_range(&mut self, range: Range<usize>) {
        let start = self.byte_index(range.start);
        let end = self.byte_index(range.end);
        let mut updated =
            Zeroizing::new(String::with_capacity(self.password.len() - (end - start)));
        updated.push_str(&self.password[..start]);
        updated.push_str(&self.password[end..]);
        *self.password = updated;
        self.mask
            .drain(range.start.min(self.mask.len())..range.end.min(self.mask.len()));
    }

    // egui uses this to replay undo/redo history, which only contains masks.
    fn replace_with(&mut self, _text: &str) {}
}

impl SecretBuffer<'_> {
    fn byte_index(&self, char_index: usize) -> usize {
        self.password
            .char_indices()
            .nth(char_index)
            .map_or(self.password.len(), |(index, _)| index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_field_does_not_report_a_change_on_undo_or_redo() {
        let ctx = egui::Context::default();
        let mut password = Zeroizing::new("abç".to_owned());
        let command = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let mut frame = |event: Option<egui::Event>| {
            let input = egui::RawInput {
                events: event.into_iter().collect(),
                ..Default::default()
            };
            let mut changed = false;
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let response = password_field(ui, &mut password, "");
                    response.request_focus();
                    changed = response.changed();
                });
            });
            (changed, password.chars().count())
        };
        assert_eq!(frame(None), (false, 3));
        assert_eq!(
            frame(Some(key(egui::Key::Backspace, egui::Modifiers::NONE))),
            (true, 2)
        );
        assert_eq!(
            frame(Some(key(egui::Key::Z, command))),
            (false, 2),
            "undo must not report a change without restoring the deleted character"
        );
        assert_eq!(frame(Some(key(egui::Key::Y, command))), (false, 2));
        assert_eq!(
            frame(Some(key(egui::Key::Z, command | egui::Modifiers::SHIFT))),
            (false, 2)
        );
        assert_eq!(&*password, "ab");
    }
}
