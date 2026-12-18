use std::{any::TypeId, ops::Range};

use eframe::egui::{self, TextBuffer};
use zeroize::Zeroizing;

pub fn password_field(ui: &mut egui::Ui, password: &mut Zeroizing<String>, hint: &str) {
    let mut buffer = SecretBuffer {
        mask: "*".repeat(password.chars().count()),
        password,
    };
    ui.add(
        egui::TextEdit::singleline(&mut buffer)
            .password(true)
            .hint_text(hint)
            .char_limit(1024),
    );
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
