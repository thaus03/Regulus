use ironrdp::cliprdr::{
    backend::CliprdrBackend,
    pdu::{
        ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
        FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
    },
};
use tokio::time::Instant;

use crate::PasteModifiers;

pub(crate) const TEXT: ClipboardFormatId = ClipboardFormatId::CF_UNICODETEXT;
pub(crate) static FORMATS: [ClipboardFormat; 1] = [ClipboardFormat::new(TEXT)];
pub(crate) const LIMIT: usize = 1024 * 1024;
pub(crate) const REJECTED: &str = "O servidor RDP recusou o texto da área de transferência.";
pub(crate) const ACK_TIMEOUT: &str = "O servidor RDP não confirmou a área de transferência.";

#[derive(Default)]
pub(crate) struct LocalClipboard {
    pub text: Option<String>,
    remote_text: Option<String>,
    outstanding: usize,
    accepted: bool,
    pub pending_paste: Option<PendingPaste>,
}

#[derive(Clone, Copy)]
pub(crate) struct PendingPaste {
    pub deadline: Instant,
    pub modifiers: PasteModifiers,
}

impl LocalClipboard {
    pub fn received(&mut self, text: &str) {
        // egui normalizes CRLF before emitting a paste event.
        self.remote_text = Some(text.replace("\r\n", "\n"));
    }

    pub fn can_paste_without_offer(&mut self, text: &str) -> bool {
        if self.remote_text.as_deref() == Some(text) {
            return true;
        }
        self.remote_text = None;
        self.already_accepted(text)
    }

    pub fn already_accepted(&self, text: &str) -> bool {
        self.accepted && self.text.as_deref() == Some(text)
    }

    pub fn await_existing_offer(&mut self, text: &str, paste: Option<PendingPaste>) -> bool {
        if self.outstanding == 0 || self.text.as_deref() != Some(text) {
            return false;
        }
        if paste.is_some() {
            self.pending_paste = paste;
        }
        true
    }

    pub fn advertised(&mut self, text: Option<String>, paste: Option<PendingPaste>) {
        self.outstanding += 1;
        self.accepted = false;
        self.remote_text = None;
        self.text = text;
        self.pending_paste = paste;
    }

    pub fn acknowledge(&mut self, accepted: bool) -> Option<Result<PasteModifiers, ()>> {
        self.outstanding = self.outstanding.checked_sub(1)?;
        if self.outstanding != 0 {
            return None;
        }
        self.accepted = accepted && self.text.is_some();
        self.pending_paste
            .take()
            .map(|paste| self.accepted.then_some(paste.modifiers).ok_or(()))
    }

    pub fn remote_offer(&mut self) {
        self.accepted = false;
        self.pending_paste = None;
    }
}

pub(crate) fn unavailable_reason(ready: bool, text: &str) -> Option<&'static str> {
    if text.len() > (LIMIT - 32) / 2 {
        Some("O texto excede o limite da área de transferência RDP.")
    } else if !ready {
        Some("A área de transferência RDP não está disponível.")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_requires_a_ready_channel_and_bounded_text() {
        assert!(unavailable_reason(false, "local text").is_some());
        assert!(unavailable_reason(true, &"a".repeat((LIMIT - 32) / 2 + 1)).is_some());
        assert!(unavailable_reason(true, "local text").is_none());
    }

    #[test]
    fn mirrored_remote_text_bypasses_advertisement_until_local_change() {
        let mut local = LocalClipboard::default();
        assert!(!local.can_paste_without_offer("remote\ntext"));

        local.remote_offer();
        local.received("remote\r\ntext");
        assert!(local.can_paste_without_offer("remote\ntext"));
        assert!(local.can_paste_without_offer("remote\ntext"));
        assert!(!local.can_paste_without_offer("different local text"));
        assert!(!local.can_paste_without_offer("remote\ntext"));

        local.received("remote\r\ntext");
        local.advertised(Some("remote\ntext".into()), None);
        assert!(!local.can_paste_without_offer("remote\ntext"));
        local.acknowledge(true);
        assert!(local.can_paste_without_offer("remote\ntext"));
    }

    #[test]
    fn paste_waits_for_the_latest_format_list_and_reuses_accepted_text() {
        let mut local = LocalClipboard::default();
        let modifiers = PasteModifiers {
            shift: true,
            ..PasteModifiers::default()
        };
        let paste = Some(PendingPaste {
            deadline: Instant::now(),
            modifiers,
        });
        local.advertised(None, None);
        local.advertised(Some("new".into()), None);
        assert!(local.await_existing_offer("new", paste));
        assert!(!local.await_existing_offer("other", paste));
        assert!(!local.already_accepted("new"));
        assert_eq!(local.acknowledge(true), None);
        assert_eq!(local.acknowledge(false), Some(Err(())));
        assert!(!local.already_accepted("new"));
        local.advertised(Some("new".into()), paste);
        assert_eq!(local.acknowledge(true), Some(Ok(modifiers)));
        assert!(local.already_accepted("new"));
        assert_eq!(local.acknowledge(true), None);
        local.remote_offer();
        assert!(!local.already_accepted("new"));
    }
}

pub(crate) enum ClipboardAction {
    Advertise,
    Acknowledged(bool),
    RemoteOffer(bool),
    Provide(ClipboardFormatId),
    Receive(String),
    DenyFile(u32),
}

#[derive(Default)]
pub(crate) struct Clipboard {
    pub actions: Vec<ClipboardAction>,
}

impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Clipboard")
    }
}

impl ironrdp::core::AsAny for Clipboard {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl CliprdrBackend for Clipboard {
    fn max_message_size(&self) -> Option<usize> {
        Some(LIMIT)
    }
    fn temporary_directory(&self) -> &str {
        ""
    }
    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }
    fn on_ready(&mut self) {}
    fn on_request_format_list(&mut self) {
        self.actions.push(ClipboardAction::Advertise);
    }
    fn on_format_list_response(&mut self, ok: bool) {
        self.actions.push(ClipboardAction::Acknowledged(ok));
    }
    fn on_process_negotiated_capabilities(&mut self, _: ClipboardGeneralCapabilityFlags) {}
    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        self.actions.push(ClipboardAction::RemoteOffer(
            formats.iter().any(|format| format.id() == TEXT),
        ));
    }
    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        self.actions.push(ClipboardAction::Provide(request.format));
    }
    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if !response.is_error()
            && let Ok(text) = response.to_unicode_string()
        {
            self.actions.push(ClipboardAction::Receive(text));
        }
    }
    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        self.actions
            .push(ClipboardAction::DenyFile(request.stream_id));
    }
    fn on_file_contents_response(&mut self, _: FileContentsResponse<'_>) {}
    fn on_lock(&mut self, _: LockDataId) {}
    fn on_unlock(&mut self, _: LockDataId) {}
}
