// Primitivas de cifragem para payloads de sinalização.
//
// Deriva chaves a partir do `room secret` (128 bits ou mais, gerado
// criptograficamente seguro) e fornece operações AEAD (cifragem com
// autenticação) para os envelopes `Signal` trocados pelo servidor
// Rendezvous.
//
// O segredo nunca é enviado ao servidor; ele fica apenas com os clientes.
// A cifragem impede que um rendezvous malicioso troque o SDP e o
// fingerprint do certificado DTLS (ataque homem-no-meio), como descrito
// na seção 5.3 do contexto.

use ring::aead;
use ring::rand::{SecureRandom, SystemRandom};
use thiserror::Error;

// Estrutura que armazena o segredo da sala e fornece operações de
// derivação de chave e cifragem AEAD para payloads de sinalização.

/// Erros da camada de cifragem.
#[derive(Debug, Error)]
pub enum CryptoError {
    // O segredo deve ter no mínimo 16 bytes (128 bits).
    #[error("room secret inválido: deve ter no mínimo 16 bytes")]
    InvalidSecretLength,

    // A mensagem excede o tamanho máximo suportado pelo AEAD.
    #[error("mensagem grande demais para o AEAD")]
    TooLarge,

    #[error("payload cifrado curto demais para conter a tag de autenticação")]
    TooShort,

    #[error("falha ao obter entropia do sistema")]
    Entropy,

    // Erro interno de cifragem.
    #[error("erro interno de cifragem: {0}")]
    Internal(String),
}

/// Segredo da sala (room secret), gerado criptograficamente seguro com
// 128 bits (16 bytes) ou mais. Nunca é enviado ao servidor de rendezvous.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomSecret(Vec<u8>);

impl RoomSecret {
    /// Cria um room secret a partir de bytes aleatórios.
    pub fn new(bytes: &[u8]) -> Result<Self, CryptoError> {
        if bytes.len() < 16 {
            return Err(CryptoError::InvalidSecretLength);
        }
        Ok(RoomSecret(bytes.to_vec()))
    }

    /// Gera um room secret aleatório de `n` bytes (mínimo 16).
    pub fn generate(n: usize) -> Result<Self, CryptoError> {
        if n < 16 {
            return Err(CryptoError::InvalidSecretLength);
        }
        let mut bytes = vec![0u8; n];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| CryptoError::Entropy)?;
        Ok(RoomSecret(bytes))
    }

    /// Retorna o comprimento do segredo em bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Retorna `true` se o segredo estiver vazio.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Retorna os bytes internos do segredo.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Contexto AEAD derivado do room secret.
//
// Esta struct armazena a chave de cifragem derivada do room secret.
// A chave é derivada usando SHA-256(room_secret || "Hydrargyum sdp"),
// resultando em 32 bytes (256 bits) compatíveis com ChaCha20Poly1305.
#[derive(Clone, Debug)]
pub struct AeadContext {
    key: Vec<u8>,
    nonce_size: usize,
    tag_size: usize,
}

impl AeadContext {
    // Cria um novo contexto AEAD a partir do room secret.
    pub fn new(secret: &RoomSecret) -> Result<Self, CryptoError> {
        use sha2::{Digest, Sha256};

        let ikm = secret.as_bytes();
        let info = b"Hydrargyum sdp";
        let mut hasher = Sha256::new();
        hasher.update(ikm);
        hasher.update(info);
        let hash = hasher.finalize();

        let key = hash.as_slice().to_vec();

        Ok(Self {
            key,
            nonce_size: 12,
            tag_size: 16,
        })
    }

    // Retorna a chave derivada (32 bytes).
    pub fn key(&self) -> &[u8] {
        &self.key
    }
}

/// Criptografia de payload de sinalização.
//
// Retorna (nonce, sealed_payload) onde sealed_payload = ciphertext + tag
// (o nonce é retornado separado para ser enviado junto ao servidor).
//
// # Erros
//
// Retorna `CryptoError::TooLarge` se a mensagem exceder o tamanho suportado,
// ou `CryptoError::Internal` se a cifra falhar.
pub fn encrypt(secret: &RoomSecret, payload: &[u8]) -> Result<(Vec<u8>, Vec<u8>), CryptoError> {
    let context = AeadContext::new(secret)?;
    let unbound_key = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &context.key)
        .map_err(|_| CryptoError::Internal("falha ao criar chave de cifragem".to_owned()))?;
    let key = aead::LessSafeKey::new(unbound_key);

    let mut nonce_bytes = vec![0u8; context.nonce_size];
    SystemRandom::new()
        .fill(&mut nonce_bytes)
        .map_err(|_| CryptoError::Internal("falha ao gerar nonce aleatório".to_owned()))?;
    let nonce = aead::Nonce::try_assume_unique_for_key(&nonce_bytes)
        .map_err(|_| CryptoError::Internal("nonce inválido".to_owned()))?;

    let mut sealed = payload.to_vec();
    key.seal_in_place_append_tag(nonce, aead::Aad::empty(), &mut sealed)
        .map_err(|_| CryptoError::Internal("falha ao cifrar payload".to_owned()))?;

    Ok((nonce_bytes, sealed))
}

/// Decifra um payload de sinalização previamente cifrado.
//
// Recebe o nonce (12 bytes) e o sealed_payload (ciphertext + tag, total
// payload_len + 16 bytes).
//
// # Erros
//
// Retorna `CryptoError::TooShort` se o payload não contém a tag de
// autenticação, `CryptoError::Entropy` se o nonce for inválido ou
// `CryptoError::Internal` se a autenticação falhar.
pub fn decrypt(
    secret: &RoomSecret,
    nonce: &[u8],
    sealed_payload: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if sealed_payload.len() < 16 {
        return Err(CryptoError::TooShort);
    }

    let context = AeadContext::new(secret)?;
    let unbound_key = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &context.key)
        .map_err(|_| CryptoError::Internal("falha ao criar chave de cifragem".to_owned()))?;
    let key = aead::LessSafeKey::new(unbound_key);

    let nonce = aead::Nonce::try_assume_unique_for_key(nonce)
        .map_err(|_| CryptoError::Internal("nonce inválido".to_owned()))?;

    let mut buffer = sealed_payload.to_vec();
    key.open_in_place(nonce, aead::Aad::empty(), &mut buffer)
        .map_err(|_| {
            CryptoError::Internal("falha ao decifrar payload (autenticação falhou)".to_owned())
        })?;

    // O open_in_place decifra in-place; o plaintext ocupa os primeiros
    // (len - tag_size) bytes. Truncamos o tag que foi consumido/verificado.
    buffer.truncate(buffer.len().saturating_sub(context.tag_size));
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let secret = RoomSecret::generate(32).unwrap();
        let payload = b"offer SDP de teste";
        let (nonce, sealed) = encrypt(&secret, payload).unwrap();
        assert_eq!(nonce.len(), 12);
        assert!(sealed.len() > payload.len());
        let decrypted = decrypt(&secret, &nonce, &sealed).unwrap();
        assert_eq!(&decrypted, payload);
    }

    #[test]
    fn wrong_secret_fails() {
        let secret_a = RoomSecret::generate(32).unwrap();
        let secret_b = RoomSecret::generate(32).unwrap();
        let payload = b"dados sigilosos";
        let (nonce, sealed) = encrypt(&secret_a, payload).unwrap();
        let resultado = decrypt(&secret_b, &nonce, &sealed);
        assert!(resultado.is_err());
    }

    #[test]
    fn tampered_payload_fails() {
        let secret = RoomSecret::generate(32).unwrap();
        let payload = b"dados originais";
        let (nonce, mut sealed) = encrypt(&secret, payload).unwrap();
        sealed[0] ^= 0x01; // corrompe um byte do ciphertext
        let resultado = decrypt(&secret, &nonce, &sealed);
        assert!(resultado.is_err());
    }

    #[test]
    fn secret_minimo_16_bytes() {
        assert!(RoomSecret::new(&[0u8; 15]).is_err());
        assert!(RoomSecret::new(&[0u8; 16]).is_ok());
    }
}
