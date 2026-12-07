//! TLS autoassinado do host e fixação da impressão digital no convite.
//!
//! O host gera um certificado ephemeral e coloca apenas a impressão digital
//! dele no convite. O convidado não depende de CA externa: confia exatamente
//! no certificado cuja impressão veio junto do convite.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use anyhow::{Context, Result};
use rcgen::{CertificateParams, KeyPair, SanType};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as RustlsError, ServerConfig, SignatureScheme,
};
use sha2::{Digest, Sha256};

/// Extrai o host de uma URL `ws://`/`wss://` para gerar o SAN do certificado.
pub fn host_from_rendezvous_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("ws") && !scheme.eq_ignore_ascii_case("wss") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if let Some(rest) = authority.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']')?;
        if !suffix.is_empty() && !suffix.starts_with(':') {
            return None;
        }
        host
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        host
    } else {
        authority
    };
    (!host.is_empty()).then(|| host.to_owned())
}

/// Material TLS do Rendezvous iniciado pelo host.
#[derive(Clone, Debug)]
pub struct HostTls {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    /// SHA-256 do certificado DER, enviada no convite e verificada pelo cliente.
    pub fingerprint: [u8; 32],
}

/// Gera um certificado autoassinado válido para o host anunciado e para o
/// loopback (onde o próprio host conecta ao seu servidor).
pub fn generate_host_tls(host: &str) -> Result<HostTls> {
    let mut params = CertificateParams::new(vec!["localhost".to_owned()])
        .context("parâmetros do certificado")?;
    params
        .subject_alt_names
        .push(SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    params
        .subject_alt_names
        .push(SanType::IpAddress(IpAddr::V6(Ipv6Addr::LOCALHOST)));

    let host = host.trim().trim_matches(['[', ']']).to_owned();
    match host.parse::<IpAddr>() {
        Ok(ip) => params.subject_alt_names.push(SanType::IpAddress(ip)),
        Err(_) if !host.is_empty() => params.subject_alt_names.push(SanType::DnsName(
            host.try_into().context("host inválido no convite")?,
        )),
        Err(_) => {}
    }

    let key = KeyPair::generate().context("geração de chave TLS")?;
    let cert = params
        .self_signed(&key)
        .context("assinatura do certificado")?;
    let cert_der = cert.der().to_vec();
    let key_der = key.serialize_der();
    let fingerprint = Sha256::digest(&cert_der).into();

    Ok(HostTls {
        cert_der,
        key_der,
        fingerprint,
    })
}

pub fn server_config(tls: &HostTls) -> Result<Arc<ServerConfig>> {
    let cert = CertificateDer::from(tls.cert_der.clone());
    let key = PrivateKeyDer::try_from(tls.key_der.clone())
        .map_err(|error| anyhow::anyhow!("chave TLS inválida: {error}"))?;
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .context("configuração TLS do servidor")?;
    Ok(Arc::new(config))
}

/// Cliente que aceita somente o certificado com esta impressão digital.
pub fn pinned_client_config(fingerprint: &[u8; 32]) -> Result<Arc<ClientConfig>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("versões TLS padrão")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier {
            fingerprint: *fingerprint,
        }))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[derive(Debug)]
struct PinnedVerifier {
    fingerprint: [u8; 32],
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let digest = Sha256::digest(end_entity.as_ref());
        if digest.as_slice() == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            let received: String = digest
                .as_slice()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            log::warn!("TLS: impressão do servidor {received} não corresponde à fixada no convite");
            Err(RustlsError::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificado_gerado_tem_impressao_unica() {
        let first = generate_host_tls("192.168.1.10").unwrap();
        let second = generate_host_tls("192.168.1.10").unwrap();
        assert_eq!(first.fingerprint.len(), 32);
        assert_ne!(first.fingerprint, second.fingerprint);
        assert!(pinned_client_config(&first.fingerprint).is_ok());
        assert!(server_config(&first).is_ok());
    }
}
