//! Протокол релея (ADR‑029): клиент регистрируется подписанным ключом устройства
//! приветствием с доказательством свежести, затем открывает каналы к другим AID —
//! релей переносит байты каналов как есть. Внутри канала — рукопожатие и MLS самих
//! сторон, релею недоступные; его identity-проверка нужна только для маршрутизации.

use serde::{Deserialize, Serialize};

/// Байты одного кадра `Data`: канал не застревает за большим сообщением.
pub const RELAY_CHUNK: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RelayFrame {
    /// Клиент → реле: подписанный `Hello` (protobuf) и корневой ключ аккаунта.
    Hello {
        signed: Vec<u8>,
        root: Vec<u8>,
    },
    /// Реле → клиент: вызов — nonce для доказательства свежести.
    Challenge {
        nonce: [u8; 32],
    },
    /// Клиент → реле: [`crate::preimage::relay_proof`] ключом устройства.
    Proof {
        signature: Vec<u8>,
    },
    /// Реле → клиент: регистрация прошла; `online` — остальные AID в сети.
    Welcome {
        online: Vec<Vec<u8>>,
    },
    /// Реле → клиент: устройство (AID + ключ устройства) подключилось; AID ушёл —
    /// когда отключилось его последнее устройство.
    Joined {
        aid: Vec<u8>,
        device: Vec<u8>,
    },
    Left(Vec<u8>),
    /// Клиент → реле: открыть канал к `to`; `tag` — наш, вернётся в ответе;
    /// `device` — ключ конкретного устройства аккаунта (None — любого).
    Open {
        tag: u64,
        to: Vec<u8>,
        device: Option<Vec<u8>>,
    },
    /// Реле → клиент: канал открыт; тот же `tag` и номер канала для `Data`.
    Opened {
        tag: u64,
        pipe: u64,
    },
    /// Реле → клиент: адресат не в сети.
    Offline {
        tag: u64,
    },
    /// Реле → клиент: `from` открыл канал к нам с номером `pipe`.
    Incoming {
        pipe: u64,
        from: Vec<u8>,
    },
    /// Обе стороны: байты канала (не больше [`RELAY_CHUNK`]).
    Data {
        pipe: u64,
        bytes: Vec<u8>,
    },
    /// Обе стороны: канал закрыт.
    Close {
        pipe: u64,
    },
    /// Клиент → релею: сохранить для `to`, пока тот не заберет (M4, офлайн‑доставка):
    /// `message` — номер сообщения отправителя, вернётся в `Delivered`; `bytes` —
    /// не больше [`RELAY_CHUNK`], внутри кадр `Mls` (релею недоступен).
    Store {
        to: Vec<u8>,
        message: u64,
        bytes: Vec<u8>,
    },
    /// Реле → отправителю: принято на хранение.
    Stored {
        message: u64,
    },
    /// Реле → отправителю: не принято — квота, размер или адресат — это вы.
    Rejected {
        message: u64,
    },
    /// Реле → получателю: накопленное (при регистрации и когда вы в сети).
    Spooled {
        items: Vec<SpoolItem>,
    },
    /// Получатель → релею: забрано, удалить; отправителю (если в сети) — `Delivered`.
    SpoolAck {
        ids: Vec<u64>,
    },
    /// Реле → отправителю: получатель забрал сообщения.
    Delivered {
        to: Vec<u8>,
        messages: Vec<u64>,
    },
    Ping,
    Pong,
}

/// Одна запись спула: от кого, номер сообщения отправителя и байты кадра.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpoolItem {
    pub id: u64,
    pub from: Vec<u8>,
    pub message: u64,
    pub bytes: Vec<u8>,
}

/// Кадр релея в байты (varint длины + postcard, как кадры транспорта).
pub fn encode(frame: &RelayFrame, out: &mut Vec<u8>) -> Result<(), String> {
    let body = postcard::to_stdvec(frame).map_err(|e| e.to_string())?;
    crate::framing::encode(&body, out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodus::protocol::v1::Hello;
    use ed25519_dalek::{Signer, SigningKey};

    fn hello() -> (Hello, SigningKey, SigningKey) {
        let (root, device) = (
            SigningKey::from_bytes(&[1; 32]),
            SigningKey::from_bytes(&[2; 32]),
        );
        let mut c = crate::nodus::protocol::v1::DeviceCredential {
            protocol_version: crate::PROTOCOL_VERSION,
            aid: crate::preimage::aid(&root.verifying_key().to_bytes()).to_vec(),
            device_id: vec![7; 16],
            device_pk: device.verifying_key().to_bytes().to_vec(),
            issued_at_s: 1,
            expiry_s: 0,
            serial: vec![9; 16],
            capabilities: 0,
            signature: vec![],
        };
        c.signature = root
            .sign(&crate::preimage::device_credential(&c).unwrap())
            .to_bytes()
            .to_vec();
        let mut h = Hello {
            version_min: 1,
            version_max: 1,
            aid: c.aid.clone(),
            device_id: c.device_id.clone(),
            credential: Some(c),
            revocations_digest: [0u8; 32].to_vec(),
            features: vec!["mls".into()],
            max_envelope: 1,
            max_frame: 1,
            nonce: vec![3; 32],
            timestamp_ms: 1,
            connection_id: vec![4; 16],
            signature: vec![],
        };
        h.signature = device
            .sign(&crate::preimage::hello(&h).unwrap())
            .to_bytes()
            .to_vec();
        (h, root, device)
    }

    #[test]
    fn relay_registration_is_verified_and_fresh() {
        let (h, root, device) = hello();
        let root = root.verifying_key().to_bytes();
        let (aid, device_pk) = crate::verify_relay_hello(&h, &root).unwrap();
        assert_eq!(aid.to_vec(), h.aid);
        let nonce = [9u8; 32];
        let sig = device
            .sign(&crate::preimage::relay_proof(&h, &nonce).unwrap())
            .to_bytes()
            .to_vec();
        crate::verify_relay_proof(&sig, &h, &nonce, &device_pk).unwrap();
        assert!(crate::verify_relay_proof(&sig, &h, &[8u8; 32], &device_pk).is_err()); // чужой nonce — повтор не прошёл
        assert!(crate::verify_relay_hello(&h, &[5u8; 32]).is_err()); // чужой корневой ключ
        let mut bad = h.clone();
        bad.signature[0] ^= 1;
        assert!(crate::verify_relay_hello(&bad, &root).is_err()); // подпись приветствия
    }

    #[test]
    fn relay_frames_roundtrip() {
        for f in [
            RelayFrame::Hello {
                signed: vec![1],
                root: vec![2; 32],
            },
            RelayFrame::Challenge { nonce: [7; 32] },
            RelayFrame::Opened { tag: 3, pipe: 4 },
            RelayFrame::Data {
                pipe: 4,
                bytes: vec![9; 100],
            },
            RelayFrame::Pong,
        ] {
            let mut wire = Vec::new();
            encode(&f, &mut wire).unwrap();
            let mut dec = crate::framing::Decoder::new();
            dec.feed(&wire).unwrap();
            let back: RelayFrame = postcard::from_bytes(&dec.pop().unwrap()).unwrap();
            assert_eq!(back, f);
        }
    }
}
