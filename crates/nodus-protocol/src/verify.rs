//! Проверка подписей Ed25519 (baseline §2): сначала форма и длины полей, затем
//! подпись по canonical preimage. Политика срока действия — на совести вызывающего.

use crate::nodus::protocol::v1::{DeviceCredential, DeviceRevocation, Envelope, Hello};
use crate::preimage;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    #[error("поле «{0}»: {1}")]
    Malformed(&'static str, &'static str),
    #[error("подпись неверна")]
    Signature,
    #[error(transparent)]
    Preimage(#[from] PreimageError),
}

use crate::preimage::PreimageError;

/// Подпись `signature` над `preimage` ключом `public_key` (32 байта Ed25519).
pub fn verify(preimage: &[u8], signature: &[u8], public_key: &[u8; 32]) -> Result<(), VerifyError> {
    let key = VerifyingKey::from_bytes(public_key)
        .map_err(|_| VerifyError::Malformed("public_key", "не Ed25519"))?;
    let signature = Signature::from_slice(signature)
        .map_err(|_| VerifyError::Malformed("signature", "не 64 байта или повреждена"))?;
    key.verify_strict(preimage, &signature)
        .map_err(|_| VerifyError::Signature)
}

fn hash(preimage: &[u8]) -> [u8; 32] {
    Sha256::digest(preimage).into()
}

/// Конверт подписан ключом устройства отправителя, заголовок сходится с payload.
pub fn verify_envelope(env: &Envelope, device_pk: &[u8; 32]) -> Result<(), VerifyError> {
    let h = env
        .header
        .as_ref()
        .ok_or(VerifyError::Malformed("header", "нет заголовка"))?;
    if env.payload.len() != h.payload_length as usize {
        return Err(VerifyError::Malformed(
            "payload_length",
            "расходится с payload",
        ));
    }
    if env.payload.len() > crate::MAX_ENVELOPE_PAYLOAD {
        return Err(VerifyError::Malformed("payload", "больше 1 МиБ"));
    }
    if h.payload_hash != hash(&env.payload) {
        return Err(VerifyError::Malformed(
            "payload_hash",
            "не SHA-256(payload)",
        ));
    }
    verify(&preimage::envelope(h)?, &env.signature, device_pk)
}

/// Креденшел подписан корневым ключом того аккаунта, чей AID в нём указан.
pub fn verify_credential(c: &DeviceCredential, root_pk: &[u8; 32]) -> Result<(), VerifyError> {
    if c.aid != preimage::aid(root_pk) {
        return Err(VerifyError::Malformed(
            "aid",
            "не соответствует корневому ключу",
        ));
    }
    verify(&preimage::device_credential(c)?, &c.signature, root_pk)
}

pub fn verify_revocation(r: &DeviceRevocation, root_pk: &[u8; 32]) -> Result<(), VerifyError> {
    if r.aid != preimage::aid(root_pk) {
        return Err(VerifyError::Malformed(
            "aid",
            "не соответствует корневому ключу",
        ));
    }
    verify(&preimage::device_revocation(r)?, &r.signature, root_pk)
}

pub fn verify_hello(h: &Hello, device_pk: &[u8; 32]) -> Result<(), VerifyError> {
    verify(&preimage::hello(h)?, &h.signature, device_pk)
}

/// Вызов подписан ключом устройства той стороны, что его отправила.
pub fn verify_challenge(
    signature: &[u8],
    initiator: &Hello,
    responder: &Hello,
    device_pk: &[u8; 32],
) -> Result<(), VerifyError> {
    verify(
        &preimage::challenge(initiator, responder)?,
        signature,
        device_pk,
    )
}
