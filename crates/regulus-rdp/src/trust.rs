use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use sha2::{Digest, Sha256};
use tokio_rustls::rustls::{
    self, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};

pub(crate) fn fingerprint(cert: &[u8]) -> String {
    format!("{:x}", Sha256::digest(cert))
}

pub(crate) struct Pins(PathBuf);

impl Pins {
    pub fn new(directory: &Path) -> Self {
        Self(directory.join("rdp-certs.toml"))
    }

    fn load(&self) -> io::Result<BTreeMap<String, String>> {
        match fs::read_to_string(&self.0) {
            Ok(contents) => toml::from_str(&contents).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error),
        }
    }

    pub fn get(&self, endpoint: &str) -> io::Result<Option<String>> {
        Ok(self.load()?.remove(endpoint))
    }

    pub fn accept(&self, endpoint: &str, fingerprint: &str, persist: bool) -> io::Result<()> {
        let mut pins = self.load()?;
        match pins.get(endpoint) {
            Some(pin) if pin != fingerprint => {
                return Err(io::Error::other("O certificado RDP mudou."));
            }
            Some(_) => return Ok(()),
            None if !persist => return Ok(()),
            None => {}
        }
        pins.insert(endpoint.to_owned(), fingerprint.to_owned());
        use io::Write as _;
        let mut file =
            tempfile::NamedTempFile::new_in(self.0.parent().expect("certificate store directory"))?;
        file.write_all(toml::to_string(&pins).map_err(io::Error::other)?.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&self.0).map_err(|error| error.error)?;
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct Verifier {
    pub provider: Arc<CryptoProvider>,
    pub pin: Option<String>,
    pub changed: AtomicBool,
}

impl Verifier {
    pub fn changed(&self) -> bool {
        self.changed.load(Ordering::Relaxed)
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if self
            .pin
            .as_ref()
            .is_some_and(|pin| *pin != fingerprint(cert.as_ref()))
        {
            self.changed.store(true, Ordering::Relaxed);
            return Err(rustls::CertificateError::ApplicationVerificationFailure.into());
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_once_is_not_saved_and_changed_pin_cannot_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let pins = Pins::new(dir.path());
        let key = "server:3389";
        let original = fingerprint(b"original");
        let changed = fingerprint(b"changed");
        pins.accept(key, &original, false).unwrap();
        assert_eq!(pins.get(key).unwrap(), None);
        pins.accept(key, &original, true).unwrap();
        assert!(pins.accept(key, &changed, true).is_err());
        assert!(pins.accept(key, &changed, false).is_err());
        assert_eq!(pins.get(key).unwrap(), Some(original));
        assert_eq!(pins.get("server:3390").unwrap(), None);
    }
}
