//! Транспорт Nodus: protobuf-структуры (prost), канонические preimage для
//! подписей и varint-кадрирование (baseline §4–5, NWP §3, §5.1, §6).
//!
//! Protobuf — только транспорт; подписи считаются по preimage из [`preimage`],
//! никогда по байтам protobuf. AID — [`aid`]. Приглашения — [`invite`]. Проверка подписи и длин — [`verify_envelope`],
//! [`verify_credential`], [`verify_revocation`], [`verify_hello`], [`verify_challenge`].

pub mod framing;
pub mod invite;
pub mod preimage;
pub mod relay;
pub mod stun;
pub mod tls;
mod verify;

pub use invite::{
    INVITE_PREFIX, InviteError, MSG_PREFIX, invite_url, message_url, parse_invite_url,
    parse_message_url, verify_invite,
};
pub use preimage::{
    CHALLENGE_DOMAIN, DEVICE_CREDENTIAL_DOMAIN, DEVICE_REVOCATION_DOMAIN, ENVELOPE_SIGN_DOMAIN,
    HELLO_DOMAIN, PreimageError, RELAY_DOMAIN, aid, challenge, device_credential,
    device_revocation, envelope, features, hello, relay_proof,
};
pub use relay::{RELAY_CHUNK, RelayFrame};
pub use tls::BoxWire;
pub use verify::{
    VerifyError, verify, verify_challenge, verify_credential, verify_envelope, verify_hello,
    verify_relay_hello, verify_relay_proof, verify_revocation,
};

pub mod nodus {
    pub mod protocol {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/nodus.protocol.v1.rs"));
        }
    }
}

/// Полезная нагрузка конверта — не больше 1 МиБ (baseline §14).
pub const MAX_ENVELOPE_PAYLOAD: usize = 1024 * 1024;

/// Старшая версия протокола, которую говорит эта сборка.
pub const PROTOCOL_VERSION: u32 = 1;
