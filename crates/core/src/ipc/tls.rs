//! The line's TLS (rustls): edualcd's, with the certificate it made itself, and a window's,
//! which trusts only the certificate it was paired with.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};

use super::pairing::Fingerprint;

// rustls is built with its `ring` feature alone, so `builder()` takes ring's provider. rustls
// 0.23.48 deprecates naming it (`crypto::ring::default_provider`); rustls 0.24 moves it to the
// `rustls-ring` crate, which tokio-rustls 0.26 can't take yet.

/// A window's TLS, trusting only the certificate whose SHA-256 is `pinned`.
#[must_use]
pub fn client(pinned: Fingerprint) -> rustls::ClientConfig {
    trusting(Trust::Pinned(pinned))
}

/// A window's TLS as it pairs with a short code, taking any certificate: the pairing's proofs
/// then check it is the one of the edualcd that knows the code (`ipc::pake`).
#[must_use]
pub fn pairing_client() -> rustls::ClientConfig {
    trusting(Trust::ProvedByPairing)
}

#[expect(
    clippy::disallowed_types,
    reason = "rustls takes a verifier of one's own only as an Arc<dyn ServerCertVerifier>"
)]
fn trusting(trust: Trust) -> rustls::ClientConfig {
    let builder = rustls::ClientConfig::builder();
    let verifier = Pinned {
        trust,
        algorithms: builder.crypto_provider().signature_verification_algorithms,
    };
    builder
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(verifier))
        .with_no_client_auth()
}

/// Which certificate a window's TLS takes.
#[derive(Debug, Clone, Copy)]
enum Trust {
    /// The one whose SHA-256 this is.
    Pinned(Fingerprint),
    /// Any: the caller must check the certificate the handshake saw before it trusts the line.
    ProvedByPairing,
}

/// Returns the fingerprint of the certificate `connection`'s server showed, once its handshake
/// is done.
#[must_use]
pub fn seen(connection: &rustls::ClientConnection) -> Option<Fingerprint> {
    connection
        .peer_certificates()?
        .first()
        .map(|certificate| Fingerprint::of(certificate))
}

/// edualcd's TLS, with its certificate (DER) and that certificate's key (PKCS #8 DER).
pub fn server(certificate: &[u8], key: &[u8]) -> Result<rustls::ServerConfig, rustls::Error> {
    rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(certificate.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec())),
        )
}

/// Trusts the one certificate paired with, or any as a window pairs: its name and signer aren't
/// looked at (it is edualcd's own, signed by itself), but the handshake is still checked to be
/// signed with its key.
#[derive(Debug)]
struct Pinned {
    trust: Trust,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.trust {
            Trust::Pinned(pinned) if Fingerprint::of(end_entity) != pinned => Err(
                rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure),
            ),
            Trust::Pinned(_) | Trust::ProvedByPairing => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, certificate, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, certificate, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}
