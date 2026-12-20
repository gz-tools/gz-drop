use std::{fs, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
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

/// Huella de un certificado: BLAKE3 de su DER, en hexadecimal.
pub fn huella_de(cert: &[u8]) -> String {
    blake3::hash(cert).to_hex().to_string()
}

/// Certificado autofirmado del dispositivo. Su huella identifica al equipo.
pub struct Identidad {
    pub cert: CertificateDer<'static>,
    pub clave: PrivateKeyDer<'static>,
    pub huella: String,
}

impl Clone for Identidad {
    fn clone(&self) -> Self {
        Self { cert: self.cert.clone(), clave: self.clave.clone_key(), huella: self.huella.clone() }
    }
}

pub fn nueva_identidad(nombre: &str) -> Result<Identidad> {
    let ck = rcgen::generate_simple_self_signed(vec![nombre.to_string()])?;
    let cert = ck.cert.der().clone();
    let huella = huella_de(&cert);
    let clave = PrivatePkcs8KeyDer::from(ck.key_pair.serialize_der()).into();
    Ok(Identidad { cert, clave, huella })
}

/// La identidad guardada en `carpeta` (`cert.der` y `clave.der`), o una nueva que se guarda allí.
/// Que no cambie entre arranques es lo que permite reconocer a un favorito.
pub fn identidad_guardada(carpeta: &Path) -> Result<Identidad> {
    let (pc, pk) = (carpeta.join("cert.der"), carpeta.join("clave.der"));
    if let (Ok(c), Ok(k)) = (fs::read(&pc), fs::read(&pk)) {
        let cert = CertificateDer::from(c);
        return Ok(Identidad {
            huella: huella_de(&cert),
            cert,
            clave: PrivatePkcs8KeyDer::from(k).into(),
        });
    }
    let id = nueva_identidad("gzdrop")?;
    fs::create_dir_all(carpeta)?;
    fs::write(&pc, id.cert.as_ref()).context("no se pudo guardar el certificado")?;
    fs::write(&pk, id.clave.secret_der()).context("no se pudo guardar la clave")?;
    Ok(id)
}

pub fn config_servidor(id: &Identidad) -> Result<quinn::ServerConfig> {
    let p = proveedor();
    let mut c = rustls::ServerConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        // Se pide el certificado de quien envía, sin exigirlo: así el receptor sabe su huella.
        .with_client_cert_verifier(Arc::new(ClienteCualquiera(p)))
        .with_single_cert(vec![id.cert.clone()], id.clave.clone_key())?;
    c.alpn_protocols = vec![ALPN.to_vec()];
    let mut s = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(c)?));
    s.transport_config(transporte());
    Ok(s)
}

/// `huella`: la que anunció el receptor. Si el certificado no coincide, la conexión falla.
/// Sin huella (envío por dirección desde la línea de comandos) se acepta cualquiera.
/// `yo`: el certificado propio, para que el receptor sepa quién envía.
pub fn config_cliente(huella: Option<String>, yo: Option<&Identidad>) -> Result<quinn::ClientConfig> {
    let p = proveedor();
    let b = rustls::ClientConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Fijado { proveedor: p, huella }));
    let mut c = match yo {
        Some(id) => b.with_client_auth_cert(vec![id.cert.clone()], id.clave.clone_key())?,
        None => b.with_no_client_auth(),
    };
    c.alpn_protocols = vec![ALPN.to_vec()];
    let mut cc = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(c)?));
    cc.transport_config(transporte());
    Ok(cc)
}

/// Cliente TLS para TCP (HTTPS de LocalSend): TLS 1.2 o 1.3 y la misma comprobación de huella.
pub fn config_cliente_tcp(huella: Option<String>) -> Result<rustls::ClientConfig> {
    let p = proveedor();
    Ok(rustls::ClientConfig::builder_with_provider(p.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Fijado { proveedor: p, huella }))
        .with_no_client_auth())
}

/// Huella del certificado que presentó el otro lado, si presentó uno.
pub fn huella_remota(conn: &quinn::Connection) -> Option<String> {
    let id = conn.peer_identity()?;
    let certs = id.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    certs.first().map(|c| huella_de(c))
}

/// Los certificados son autofirmados: lo que se comprueba es la huella, como hace LocalSend,
/// y la firma del apretón de manos, que demuestra que el otro tiene la clave.
#[derive(Debug)]
struct Fijado {
    proveedor: Arc<CryptoProvider>,
    huella: Option<String>,
}

impl ServerCertVerifier for Fijado {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _intermedios: &[CertificateDer<'_>],
        _nombre: &ServerName<'_>,
        _ocsp: &[u8],
        _ahora: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match &self.huella {
            Some(h) if !h.eq_ignore_ascii_case(&huella_de(cert)) => Err(rustls::Error::General(
                "el dispositivo no es quien dice ser (la huella no coincide)".into(),
            )),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        mensaje: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(mensaje, cert, dss, &self.proveedor.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        mensaje: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(mensaje, cert, dss, &self.proveedor.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.proveedor.signature_verification_algorithms.supported_schemes()
    }
}

#[derive(Debug)]
struct ClienteCualquiera(Arc<CryptoProvider>);

impl ClientCertVerifier for ClienteCualquiera {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _cert: &CertificateDer<'_>,
        _intermedios: &[CertificateDer<'_>],
        _ahora: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        mensaje: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(mensaje, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        mensaje: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(mensaje, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
