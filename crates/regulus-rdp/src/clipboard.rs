use ironrdp::cliprdr::{
    backend::CliprdrBackend,
    pdu::{
        ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
        FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
    },
};

pub(crate) const TEXT: ClipboardFormatId = ClipboardFormatId::CF_UNICODETEXT;
pub(crate) static FORMATS: [ClipboardFormat; 1] = [ClipboardFormat::new(TEXT)];
pub(crate) const LIMIT: usize = 1024 * 1024;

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
}

pub(crate) enum ClipboardAction {
    Advertise,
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
