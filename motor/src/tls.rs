use std::{sync::Arc, time::Duration};

use anyhow::Result;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    DigitallySignedStruct, SignatureScheme,
};

use crate::protocolo::ALPN;

/// `ring` evita tener que compilar aws-lc (cmake + nasm en Windows).
/// rustls lo marca como obsoleto porque no trae intercambio de claves poscuántico;
/// pasar a aws-lc-rs más adelante solo cambia esta función.
#[allow(deprecated)]
pub fn proveedor() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub fn instalar_proveedor() {
    let _ = Arc::unwrap_or_clone(proveedor()).install_default();
}

/// Ventanas grandes para que un solo flujo llene una Wi‑Fi o un cable de 1 Gb/s.
pub fn transporte() -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.max_concurrent_uni_streams(256u32.into());
    t.stream_receive_window((32u32 << 20).into());
    t.receive_window((256u32 << 20).into());
    t.send_window(256 << 20);
    t.keep_alive_interval(Some(Duration::from_secs(5)));
    t.max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()));
    Arc::new(t)
}

/// Certificado autofirmado del dispositivo. Su huella identifica al equipo.
pub struct Identidad {
    pub cert: CertificateDer<'static>,
    pub clave: PrivateKeyDer<'static>,
    pub huella: String,
}

pub fn nueva_identidad(nombre: &str) -> Result<Identidad> {
    let ck = rcgen::generate_simple_self_signed(vec![nombre.to_string()])?;
    let cert = ck.cert.der().clone();
    let huella = blake3::hash(&cert).to_hex().to_string();
    let clave = PrivatePkcs8KeyDer::from(ck.key_pair.serialize_der()).into();
    Ok(Identidad {
        cert,
        clave,
        huella,
    })
}

pub fn config_servidor(id: &Identidad) -> Result<quinn::ServerConfig> {
    let mut c = rustls::ServerConfig::builder_with_provider(proveedor())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![id.cert.clone()], id.clave.clone_key())?;
    c.alpn_protocols = vec![ALPN.to_vec()];
    let mut s = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(c)?));
    s.transport_config(transporte());
    Ok(s)
}

pub fn config_cliente() -> Result<quinn::ClientConfig> {
    let p = proveedor();
    let mut c = rustls::ClientConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AceptarCualquiera(p)))
        .with_no_client_auth();
    c.alpn_protocols = vec![ALPN.to_vec()];
    let mut cc = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(c)?));
    cc.transport_config(transporte());
    Ok(cc)
}

/// PROTOTIPO: acepta cualquier certificado (el canal va cifrado, pero sin
/// comprobar identidad). La app fijará la huella del dispositivo descubierto,
/// como hace LocalSend.
#[derive(Debug)]
struct AceptarCualquiera(Arc<CryptoProvider>);

impl ServerCertVerifier for AceptarCualquiera {
    fn verify_server_cert(
        &self,
        _cert: &CertificateDer<'_>,
        _intermedios: &[CertificateDer<'_>],
        _nombre: &ServerName<'_>,
        _ocsp: &[u8],
        _ahora: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        mensaje: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            mensaje,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        mensaje: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            mensaje,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
