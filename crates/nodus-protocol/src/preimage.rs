//! Канонические preimage для подписей (baseline §4, NWP §5.1): домен-метка ASCII
//! с NUL, затем поля по порядку. Целые — big-endian фиксированной ширины;
//! идентификаторы и хеши — фиксированной ширины; прочие байтовые поля — с длиной
//! u32 BE. Protobuf-кодирование здесь не участвует: подпись не зависит от того,
//! как сериализован конверт.

use crate::nodus::protocol::v1::{DeviceCredential, DeviceRevocation, EnvelopeHeader, Hello};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub const ENVELOPE_SIGN_DOMAIN: &[u8] = b"NODUS-ENVELOPE-SIGN-v1\0";
pub const DEVICE_CREDENTIAL_DOMAIN: &[u8] = b"NODUS-DEVICE-CREDENTIAL-v1\0";
pub const DEVICE_REVOCATION_DOMAIN: &[u8] = b"NODUS-DEVICE-REVOCATION-v1\0";
pub const HELLO_DOMAIN: &[u8] = b"NODUS-HELLO-v1\0";
/// Решение внесено в NWP §0: вызов связывает оба Hello через хеши их preimage.
pub const CHALLENGE_DOMAIN: &[u8] = b"NODUS-CHALLENGE-v1\0";
/// Доказательство свежести регистрации у релея (ADR‑029): вызов релея — его nonce.
pub const RELAY_DOMAIN: &[u8] = b"NODUS-RELAY-v1\0";
const AID_DOMAIN: &[u8] = b"NODUS-AID-v1";

/// Идентификатор аккаунта: `SHA256("NODUS-AID-v1" ‖ открытый корневой ключ)` (baseline §3).
pub fn aid(account_pk: &[u8; 32]) -> [u8; 32] {
    Sha256::digest([AID_DOMAIN, account_pk].concat()).into()
}

/// Поле с неверной длиной или значением: подписывать и проверять такое нельзя.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("поле «{0}»: {1}")]
pub struct PreimageError(pub &'static str, pub &'static str);

/// Конструктор preimage: неверные длины и значения отбраковываются до подписания.
struct Preimage(Vec<u8>);

impl Preimage {
    fn new(domain: &[u8]) -> Self {
        let mut v = Vec::with_capacity(192);
        v.extend_from_slice(domain);
        Self(v)
    }

    /// Идентификатор или хеш фиксированной ширины.
    fn fixed(
        mut self,
        field: &'static str,
        bytes: &[u8],
        len: usize,
    ) -> Result<Self, PreimageError> {
        if bytes.len() != len {
            return Err(PreimageError(field, "неверная длина"));
        }
        self.0.extend_from_slice(bytes);
        Ok(self)
    }

    /// Целое `width` байт big-endian; значение, не влезающее в ширину, — ошибка.
    fn uint(
        mut self,
        field: &'static str,
        value: u64,
        width: usize,
    ) -> Result<Self, PreimageError> {
        let max = if width == 8 {
            u64::MAX
        } else {
            (1u64 << (8 * width)) - 1
        };
        if value > max {
            return Err(PreimageError(field, "вне диапазона"));
        }
        self.0.extend_from_slice(&value.to_be_bytes()[8 - width..]);
        Ok(self)
    }

    /// Байтовое поле переменной длины: длина u32 BE + байты.
    fn sized(mut self, bytes: &[u8]) -> Self {
        self.0
            .extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        self.0.extend_from_slice(bytes);
        self
    }

    fn finish(self) -> Vec<u8> {
        self.0
    }
}

/// `NODUS-ENVELOPE-SIGN-v1\0 || protocol_major_u16 || AID_32 || device_id_16 ||
/// envelope_id_16 || created_at_u64 || expires_at_u64 || recipient_kind_u8 ||
/// recipient_id_len_u32 || recipient_id || payload_kind_u16 || payload_len_u32 || SHA256(payload)`
pub fn envelope(h: &EnvelopeHeader) -> Result<Vec<u8>, PreimageError> {
    use crate::nodus::protocol::v1::{PayloadKind, RecipientKind};
    let recipient_len = match RecipientKind::try_from(h.recipient_kind) {
        Ok(RecipientKind::RecipientDirect) => 32,
        Ok(RecipientKind::RecipientGroup) => 16,
        _ => return Err(PreimageError("recipient_kind", "не задан или неизвестен")),
    };
    if h.recipient_id.len() != recipient_len {
        return Err(PreimageError("recipient_id", "неверная длина"));
    }
    if PayloadKind::try_from(h.payload_kind).is_err() {
        return Err(PreimageError("payload_kind", "не задан или неизвестен"));
    }
    if h.payload_length as usize > crate::MAX_ENVELOPE_PAYLOAD {
        return Err(PreimageError("payload_length", "больше 1 МиБ"));
    }
    Ok(Preimage::new(ENVELOPE_SIGN_DOMAIN)
        .uint("protocol_version", h.protocol_version.into(), 2)?
        .fixed("sender_aid", &h.sender_aid, 32)?
        .fixed("sender_device_id", &h.sender_device_id, 16)?
        .fixed("envelope_id", &h.envelope_id, 16)?
        .uint("created_at_ms", h.created_at_ms, 8)?
        .uint("expires_at_ms", h.expires_at_ms, 8)?
        .uint("recipient_kind", (h.recipient_kind as u8).into(), 1)?
        .sized(&h.recipient_id)
        .uint("payload_kind", (h.payload_kind as u16).into(), 2)?
        .uint("payload_length", h.payload_length.into(), 4)?
        .fixed("payload_hash", &h.payload_hash, 32)?
        .finish())
}

/// Канонический креденшел — он же preimage подписи: `NODUS-DEVICE-CREDENTIAL-v1\0
/// || protocol_major_u16 || AID_32 || device_id_16 || device_pk_32 || issued_at_u64
/// || expiry_u64 || serial_16 || capabilities_u64`.
pub fn device_credential(c: &DeviceCredential) -> Result<Vec<u8>, PreimageError> {
    Ok(Preimage::new(DEVICE_CREDENTIAL_DOMAIN)
        .uint("protocol_version", c.protocol_version.into(), 2)?
        .fixed("aid", &c.aid, 32)?
        .fixed("device_id", &c.device_id, 16)?
        .fixed("device_pk", &c.device_pk, 32)?
        .uint("issued_at_s", c.issued_at_s, 8)?
        .uint("expiry_s", c.expiry_s, 8)?
        .fixed("serial", &c.serial, 16)?
        .uint("capabilities", c.capabilities, 8)?
        .finish())
}

/// `NODUS-DEVICE-REVOCATION-v1\0 || AID || device_id || serial || revoked_at_u64 || reason_code_u16`.
pub fn device_revocation(r: &DeviceRevocation) -> Result<Vec<u8>, PreimageError> {
    Ok(Preimage::new(DEVICE_REVOCATION_DOMAIN)
        .fixed("aid", &r.aid, 32)?
        .fixed("device_id", &r.device_id, 16)?
        .fixed("serial", &r.serial, 16)?
        .uint("revoked_at_s", r.revoked_at_s, 8)?
        .uint("reason_code", r.reason_code.into(), 2)?
        .finish())
}

/// `NODUS-RELAY-v1\0 || nonce_32 || SHA256(preimage Hello)`.
pub fn relay_proof(h: &Hello, nonce: &[u8; 32]) -> Result<Vec<u8>, PreimageError> {
    Ok(Preimage::new(RELAY_DOMAIN)
        .fixed("nonce", nonce, 32)?
        .fixed("hello", &Sha256::digest(hello(h)?), 32)?
        .finish())
}

/// Канонические имена возможностей: отсортированы, без повторов, каждое —
/// `len_u32 || name`; 1–32 байта `[a-z0-9_]`.
pub fn features(names: &[String]) -> Result<Vec<u8>, PreimageError> {
    let mut sorted = BTreeSet::new();
    for name in names {
        let ok = !name.is_empty()
            && name.len() <= 32
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !ok {
            return Err(PreimageError(
                "features",
                "не [a-z0-9_], пусто или длиннее 32",
            ));
        }
        sorted.insert(name);
    }
    let mut out = Vec::new();
    for name in sorted {
        out.extend_from_slice(&(name.len() as u32).to_be_bytes());
        out.extend_from_slice(name.as_bytes());
    }
    Ok(out)
}

/// `NODUS-HELLO-v1\0 || AID || device_id || nonce_32 || peer_connection_id_16 ||
/// timestamp_u64 || SHA256(canonical_credential) || SHA256(canonical_features)`.
pub fn hello(h: &Hello) -> Result<Vec<u8>, PreimageError> {
    let credential = device_credential(
        h.credential
            .as_ref()
            .ok_or(PreimageError("credential", "нет креденшела"))?,
    )?;
    Ok(Preimage::new(HELLO_DOMAIN)
        .fixed("aid", &h.aid, 32)?
        .fixed("device_id", &h.device_id, 16)?
        .fixed("nonce", &h.nonce, 32)?
        .fixed("connection_id", &h.connection_id, 16)?
        .uint("timestamp_ms", h.timestamp_ms, 8)?
        .fixed("credential_hash", &Sha256::digest(credential), 32)?
        .fixed("features_hash", &Sha256::digest(features(&h.features)?), 32)?
        .finish())
}

/// `NODUS-CHALLENGE-v1\0 || SHA256(preimage Hello инициатора) || SHA256(preimage Hello ответчика)`.
pub fn challenge(initiator: &Hello, responder: &Hello) -> Result<Vec<u8>, PreimageError> {
    Ok(Preimage::new(CHALLENGE_DOMAIN)
        .fixed("initiator", &Sha256::digest(hello(initiator)?), 32)?
        .fixed("responder", &Sha256::digest(hello(responder)?), 32)?
        .finish())
}
