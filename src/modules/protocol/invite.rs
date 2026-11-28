//! Convite copiável: `hydrargyum://` + base64url de um blob binário curto.
//!
//! O blob contém versão, URL do rendezvous, o `RoomSecret` (32 bytes) e,
//! opcionalmente, a impressão digital do certificado TLS do host (v2). O
//! formato é fechado: qualquer byte extra, versão desconhecida ou URL com
//! credenciais/query/fragmento é rejeitado. Mensagens de erro nunca devolvem
//! o texto do convite, que é um segredo de acesso.

use std::net::IpAddr;
use std::str::FromStr;

use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::modules::webrtc_transport::crypto::RoomSecret;

pub const INVITE_SCHEME: &str = "hydrargyum://";
pub const INVITE_VERSION: u8 = 2;
pub const INVITE_VERSION_V1: u8 = 1;
pub const ROOM_SECRET_LEN: usize = 32;
pub const TLS_FINGERPRINT_LEN: usize = 32;

const MAX_URL_LEN: usize = 512;
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum InviteError {
    #[error("convite inválido")]
    Invalid,
    #[error("versão do convite não suportada")]
    UnsupportedVersion,
    #[error("URL do rendezvous inválida")]
    InvalidRendezvousUrl,
    #[error("segredo da sala inválido")]
    InvalidRoomSecret,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub rendezvous_url: String,
    pub room_secret: RoomSecret,
    /// Impressão digital SHA-256 do certificado TLS do host (formato v2).
    /// Quando presente, o convidado confia apenas nesse certificado.
    pub tls_fingerprint: Option<[u8; TLS_FINGERPRINT_LEN]>,
}

impl Invite {
    /// Cria um convite v1, sem fixação de certificado. `ws://` só é aceito em
    /// builds de debug, e apenas para loopback/LAN; em releases a URL precisa
    /// ser `wss://`.
    pub fn new(rendezvous_url: String, room_secret: RoomSecret) -> Result<Self, InviteError> {
        Self::new_with_fingerprint(rendezvous_url, room_secret, None)
    }

    /// Cria um convite v2 fixado ao certificado autoassinado do host.
    pub fn new_pinned(
        rendezvous_url: String,
        room_secret: RoomSecret,
        tls_fingerprint: [u8; TLS_FINGERPRINT_LEN],
    ) -> Result<Self, InviteError> {
        Self::new_with_fingerprint(rendezvous_url, room_secret, Some(tls_fingerprint))
    }

    fn new_with_fingerprint(
        rendezvous_url: String,
        room_secret: RoomSecret,
        tls_fingerprint: Option<[u8; TLS_FINGERPRINT_LEN]>,
    ) -> Result<Self, InviteError> {
        if room_secret.len() != ROOM_SECRET_LEN {
            return Err(InviteError::InvalidRoomSecret);
        }
        validate_rendezvous_url(&rendezvous_url, cfg!(debug_assertions))?;
        Ok(Self {
            rendezvous_url,
            room_secret,
            tls_fingerprint,
        })
    }

    /// Converte o convite em texto único, sem padding na base64url.
    pub fn encode(&self) -> String {
        let url = self.rendezvous_url.as_bytes();
        let fingerprint_len = self.tls_fingerprint.map_or(0, |_| TLS_FINGERPRINT_LEN);
        let mut blob = Vec::with_capacity(3 + url.len() + ROOM_SECRET_LEN + fingerprint_len);
        blob.push(if self.tls_fingerprint.is_some() {
            INVITE_VERSION
        } else {
            INVITE_VERSION_V1
        });
        blob.extend_from_slice(&(url.len() as u16).to_be_bytes());
        blob.extend_from_slice(url);
        blob.extend_from_slice(self.room_secret.as_bytes());
        if let Some(fingerprint) = self.tls_fingerprint {
            blob.extend_from_slice(&fingerprint);
        }
        format!("{INVITE_SCHEME}{}", b64url_encode(&blob))
    }

    /// Faz o parse estrito de um convite recebido pela UI.
    pub fn parse(text: &str) -> Result<Self, InviteError> {
        Self::parse_with_policy(text, cfg!(debug_assertions))
    }

    fn parse_with_policy(text: &str, allow_insecure: bool) -> Result<Self, InviteError> {
        let encoded = text
            .strip_prefix(INVITE_SCHEME)
            .ok_or(InviteError::Invalid)?;
        let blob = b64url_decode(encoded).ok_or(InviteError::Invalid)?;
        if blob.len() < 3 {
            return Err(InviteError::Invalid);
        }
        let version = blob[0];
        if version != INVITE_VERSION && version != INVITE_VERSION_V1 {
            return Err(InviteError::UnsupportedVersion);
        }

        let url_len = u16::from_be_bytes([blob[1], blob[2]]) as usize;
        let fingerprint_len = if version == INVITE_VERSION {
            TLS_FINGERPRINT_LEN
        } else {
            0
        };
        let expected_len = 3 + url_len + ROOM_SECRET_LEN + fingerprint_len;
        if url_len == 0 || blob.len() != expected_len {
            return Err(InviteError::Invalid);
        }

        let url = std::str::from_utf8(&blob[3..3 + url_len])
            .map_err(|_| InviteError::InvalidRendezvousUrl)?
            .to_owned();
        validate_rendezvous_url(&url, allow_insecure)?;

        let secret_start = 3 + url_len;
        let secret = RoomSecret::new(&blob[secret_start..secret_start + ROOM_SECRET_LEN])
            .map_err(|_| InviteError::InvalidRoomSecret)?;
        if secret.len() != ROOM_SECRET_LEN {
            return Err(InviteError::InvalidRoomSecret);
        }

        let tls_fingerprint = if fingerprint_len > 0 {
            let tail = &blob[secret_start + ROOM_SECRET_LEN..];
            let mut fingerprint = [0u8; TLS_FINGERPRINT_LEN];
            fingerprint.copy_from_slice(tail);
            Some(fingerprint)
        } else {
            None
        };

        Ok(Self {
            rendezvous_url: url,
            room_secret: secret,
            tls_fingerprint,
        })
    }
}

/// ID opaco da sala. O segredo nunca aparece: apenas um hash com separação de
/// domínio, diferente do domínio usado pela derivação AEAD.
pub fn derive_room_id(secret: &RoomSecret) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"hydrargyum/room-id/v1\x00");
    hasher.update(secret.as_bytes());
    b64url_encode(&hasher.finalize())
}

/// Validação da URL que acompanha o convite.
///
/// `allow_insecure` é `true` somente em builds de debug e habilita `ws://`
/// para loopback/LAN. Nunca são aceitas credenciais, query ou fragmento.
pub fn validate_rendezvous_url(url: &str, allow_insecure: bool) -> Result<(), InviteError> {
    if url.is_empty() || url.len() > MAX_URL_LEN || !url.is_ascii() {
        return Err(InviteError::InvalidRendezvousUrl);
    }
    if url
        .bytes()
        .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(InviteError::InvalidRendezvousUrl);
    }
    if url.contains('@') || url.contains('?') || url.contains('#') {
        return Err(InviteError::InvalidRendezvousUrl);
    }

    let (scheme, authority) = url
        .split_once("://")
        .ok_or(InviteError::InvalidRendezvousUrl)?;
    match scheme.to_ascii_lowercase().as_str() {
        "wss" => {}
        "ws" if allow_insecure => {}
        _ => return Err(InviteError::InvalidRendezvousUrl),
    }

    if authority.is_empty() || authority.contains('/') {
        return Err(InviteError::InvalidRendezvousUrl);
    }
    let (host, port) = split_authority(authority)?;
    if port == Some(0) {
        return Err(InviteError::InvalidRendezvousUrl);
    }
    if !host_is_sane(host) {
        return Err(InviteError::InvalidRendezvousUrl);
    }
    if scheme.eq_ignore_ascii_case("ws") && !is_loopback_or_lan(host) {
        return Err(InviteError::InvalidRendezvousUrl);
    }

    Ok(())
}

fn split_authority(authority: &str) -> Result<(&str, Option<u16>), InviteError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']').ok_or(InviteError::InvalidRendezvousUrl)?;
        let host = &rest[..end];
        let tail = &rest[end + 1..];
        if host.is_empty() {
            return Err(InviteError::InvalidRendezvousUrl);
        }
        let port = match tail {
            "" => None,
            value => {
                let digits = value
                    .strip_prefix(':')
                    .ok_or(InviteError::InvalidRendezvousUrl)?;
                Some(parse_port(digits)?)
            }
        };
        return Ok((host, port));
    }

    match authority.rsplit_once(':') {
        Some((host, digits)) => {
            if host.is_empty() || host.contains(':') {
                return Err(InviteError::InvalidRendezvousUrl);
            }
            Ok((host, Some(parse_port(digits)?)))
        }
        None => Ok((authority, None)),
    }
}

fn parse_port(value: &str) -> Result<u16, InviteError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(InviteError::InvalidRendezvousUrl);
    }
    value
        .parse::<u16>()
        .map_err(|_| InviteError::InvalidRendezvousUrl)
}

fn host_is_sane(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if let Ok(ip) = IpAddr::from_str(host) {
        return !ip.is_unspecified() && !ip.is_multicast();
    }
    !host.starts_with('.')
        && !host.ends_with('.')
        && !host.contains("..")
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn is_loopback_or_lan(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match IpAddr::from_str(host) {
        Ok(IpAddr::V4(addr)) => addr.is_loopback() || addr.is_private() || addr.is_link_local(),
        Ok(IpAddr::V6(addr)) => {
            addr.is_loopback() || addr.is_unicast_link_local() || addr.is_unique_local()
        }
        Err(_) => false,
    }
}

fn b64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for byte in bytes {
        acc = (acc << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 6 {
            bits -= 6;
            out.push(B64[((acc >> bits) & 0x3f) as usize] as char);
        }
        acc &= (1u32 << bits) - 1;
    }
    if bits > 0 {
        out.push(B64[((acc << (6 - bits)) & 0x3f) as usize] as char);
    }
    out
}

fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = B64.iter().position(|candidate| *candidate == byte)? as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    // Rejeita codificações não canônicas (bits de padding inconsistentes).
    if b64url_encode(&out) != text {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(byte: u8) -> RoomSecret {
        RoomSecret::new(&[byte; ROOM_SECRET_LEN]).unwrap()
    }

    #[test]
    fn convite_ida_e_volta() {
        let invite = Invite::new("wss://rendezvous.example.com".to_owned(), secret(7)).unwrap();
        let text = invite.encode();
        assert!(text.starts_with(INVITE_SCHEME));
        assert!(!text.contains('='));
        assert_eq!(Invite::parse(&text).unwrap(), invite);
    }

    #[test]
    fn convite_v2_fixa_a_impressao_do_certificado() {
        let fingerprint = [11u8; TLS_FINGERPRINT_LEN];
        let invite =
            Invite::new_pinned("wss://host.exemplo.com".to_owned(), secret(7), fingerprint)
                .unwrap();
        let text = invite.encode();
        assert!(!text.contains('='));
        assert_eq!(Invite::parse(&text).unwrap(), invite);
        assert_eq!(
            Invite::parse(&text).unwrap().tls_fingerprint,
            Some(fingerprint)
        );
    }

    #[test]
    fn convite_v1_nao_tem_impressao() {
        let invite = Invite::new("wss://host.exemplo.com".to_owned(), secret(7)).unwrap();
        let parsed = Invite::parse(&invite.encode()).unwrap();
        assert_eq!(parsed.tls_fingerprint, None);
    }

    #[test]
    fn convite_v2_rejeita_impressao_incompleta() {
        let mut blob = vec![INVITE_VERSION];
        blob.extend_from_slice(&7u16.to_be_bytes());
        blob.extend_from_slice(b"wss://x");
        blob.extend_from_slice(&[0u8; ROOM_SECRET_LEN]);
        blob.extend_from_slice(&[0u8; TLS_FINGERPRINT_LEN - 1]);
        assert_eq!(
            Invite::parse_with_policy(&format!("{INVITE_SCHEME}{}", b64url_encode(&blob)), true),
            Err(InviteError::Invalid)
        );
    }

    #[test]
    fn convite_ws_loopback_em_debug() {
        if cfg!(debug_assertions) {
            let invite = Invite::new("ws://127.0.0.1:9000".to_owned(), secret(1)).unwrap();
            assert_eq!(Invite::parse(&invite.encode()).unwrap(), invite);
        }
    }

    #[test]
    fn rejeita_versao_e_bytes_extras() {
        let mut blob = vec![INVITE_VERSION + 1];
        blob.extend_from_slice(&7u16.to_be_bytes());
        blob.extend_from_slice(b"wss://x");
        blob.extend_from_slice(&[0u8; ROOM_SECRET_LEN]);
        assert_eq!(
            Invite::parse_with_policy(&format!("{INVITE_SCHEME}{}", b64url_encode(&blob)), true),
            Err(InviteError::UnsupportedVersion)
        );

        let mut blob = vec![INVITE_VERSION];
        blob.extend_from_slice(&7u16.to_be_bytes());
        blob.extend_from_slice(b"wss://x");
        blob.extend_from_slice(&[0u8; ROOM_SECRET_LEN + 1]);
        assert_eq!(
            Invite::parse_with_policy(&format!("{INVITE_SCHEME}{}", b64url_encode(&blob)), true),
            Err(InviteError::Invalid)
        );
    }

    #[test]
    fn rejeita_url_com_credenciais_ou_query() {
        for url in [
            "wss://user:pass@rendezvous.example.com",
            "wss://rendezvous.example.com?x=1",
            "wss://rendezvous.example.com/#frag",
            "http://rendezvous.example.com",
            "wss://0.0.0.0:9000",
        ] {
            assert!(validate_rendezvous_url(url, true).is_err(), "{url}");
        }
    }

    #[test]
    fn ws_publico_so_em_debug() {
        let url = "ws://rendezvous.example.com";
        assert!(validate_rendezvous_url(url, false).is_err());
        if cfg!(debug_assertions) {
            assert!(validate_rendezvous_url(url, true).is_err());
        }
    }

    #[test]
    fn rejeita_segredo_de_tamanho_errado() {
        let mut blob = vec![INVITE_VERSION];
        blob.extend_from_slice(&7u16.to_be_bytes());
        blob.extend_from_slice(b"wss://x");
        blob.extend_from_slice(&[1u8; ROOM_SECRET_LEN - 1]);
        assert_eq!(
            Invite::parse_with_policy(&format!("{INVITE_SCHEME}{}", b64url_encode(&blob)), true),
            Err(InviteError::Invalid)
        );
    }

    #[test]
    fn erros_nao_ecoam_o_convite() {
        let text = format!("{INVITE_SCHEME}NOT_A_VALID_INVITE_PAYLOAD_123");
        let error = Invite::parse(&text).unwrap_err().to_string();
        assert!(!error.contains("NOT_A_VALID"));
        assert!(!error.contains(&text));
    }

    #[test]
    fn room_id_e_deterministico_e_opaco() {
        let first = secret(9);
        let id = derive_room_id(&first);
        assert_eq!(id, derive_room_id(&first));
        assert_ne!(id, String::from_utf8_lossy(first.as_bytes()));
        assert_ne!(id, derive_room_id(&secret(10)));
    }
}
