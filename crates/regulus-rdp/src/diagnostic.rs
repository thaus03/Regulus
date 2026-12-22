use std::{error::Error, fmt::Write as _, path::Path};

use ironrdp::{
    connector::{ConnectorError, ConnectorErrorKind},
    core::{DecodeError, EncodeError},
    pdu::{PduError, PduErrorKind},
    session::{SessionError, SessionErrorKind},
};

pub(crate) fn cause_chain(mut cause: &(dyn Error + 'static)) -> String {
    let mut chain = String::new();
    for index in 0..8 {
        if index != 0 {
            chain.push_str(" → ");
        }
        if let Some(error) = cause.downcast_ref::<ConnectorError>() {
            let kind = match error.kind() {
                ConnectorErrorKind::Encode(_) => "Encode",
                ConnectorErrorKind::Decode(_) => "Decode",
                ConnectorErrorKind::Credssp(_) => "CredSSP",
                ConnectorErrorKind::EntraAuth(_) => "EntraAuth",
                ConnectorErrorKind::Rdstls(_) => "RDSTLS",
                ConnectorErrorKind::Reason(_) => "Reason",
                ConnectorErrorKind::AccessDenied => "AccessDenied",
                ConnectorErrorKind::General => "General",
                ConnectorErrorKind::Custom => "Custom",
                ConnectorErrorKind::Negotiation(_) => "Negotiation",
                _ => "Other",
            };
            chain.push_str("IronRDP connector: ");
            append(&mut chain, kind, error.location());
        } else if let Some(error) = cause.downcast_ref::<SessionError>() {
            let kind = match error.kind() {
                SessionErrorKind::Pdu(_) => "PDU",
                SessionErrorKind::Encode(_) => "Encode",
                SessionErrorKind::Decode(_) => "Decode",
                SessionErrorKind::FastPathBulkDecompression(_) => "FastPathBulkDecompression",
                SessionErrorKind::InvalidBitmapSourceLength => "InvalidBitmapSourceLength",
                SessionErrorKind::Reason(_) => "Reason",
                SessionErrorKind::General => "General",
                SessionErrorKind::Custom => "Custom",
                _ => "Other",
            };
            chain.push_str("IronRDP session: ");
            append(&mut chain, kind, error.location());
        } else if let Some(error) = cause.downcast_ref::<PduError>() {
            let kind = match error.kind() {
                PduErrorKind::Encode => "PDU Encode",
                PduErrorKind::Decode => "PDU Decode",
                _ => "PDU Other",
            };
            append(&mut chain, kind, error.location());
        } else if let Some(error) = cause.downcast_ref::<DecodeError>() {
            append(&mut chain, "Decode", error.location());
        } else if let Some(error) = cause.downcast_ref::<EncodeError>() {
            append(&mut chain, "Encode", error.location());
        } else if let Some(error) = cause.downcast_ref::<std::io::Error>() {
            let _ = write!(chain, "I/O: {:?}", error.kind());
        } else {
            chain.push_str("causa omitida");
        }
        let Some(source) = cause.source() else { break };
        cause = source;
    }
    chain
}

fn append(chain: &mut String, kind: &str, location: &std::panic::Location<'_>) {
    let basename = Path::new(location.file())
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("?");
    let _ = write!(chain, "{kind} ({basename}:{})", location.line());
}
