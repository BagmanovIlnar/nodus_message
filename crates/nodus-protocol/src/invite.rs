//! Приглашение (baseline §3): `nodus://invite#<base64url(protobuf Invite)>`.
//! Отдельной подписи у ссылки нет и не нужно: AID — хэш корневого ключа, а
//! креденшелы внутри подписаны этим корневым ключом ([`verify_invite`]). Имя и
//! адреса — неподписанные подсказки: подменённый адрес приведёт к чужому
//! слушателю, который не докажет владение ключом устройства.

use crate::nodus::protocol::v1::Invite;
use crate::verify::{VerifyError, verify_credential};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use prost::Message;

pub const INVITE_PREFIX: &str = "nodus://invite#";
/// Протобуф приглашения целиком: 8 креденшелов и 8 адресов — и с запасом.
pub const MAX_INVITE: usize = 4096;
const MAX_ITEMS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum InviteError {
    #[error("это не ссылка приглашения (нужна «nodus://invite#…»)")]
    Prefix,
    #[error("ссылка повреждена или не закончена")]
    Encoding,
    #[error("поле «{0}»: {1}")]
    Malformed(&'static str, &'static str),
}

pub fn invite_url(invite: &Invite) -> Result<String, InviteError> {
    check(invite)?;
    Ok(format!(
        "{INVITE_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(invite.encode_to_vec())
    ))
}

/// Ссылка на сообщение: `nodus://msg#<группа MLS hex>.<автор AID hex>.<номер у автора>`.
/// Найдёт сообщение любой, у кого есть эта группа (диалог или общий чат).
pub const MSG_PREFIX: &str = "nodus://msg#";

pub fn message_url(group: &[u8], sender: &[u8], seq: i64) -> String {
    format!("{MSG_PREFIX}{}.{}.{seq}", hex(group), hex(sender))
}

pub fn parse_message_url(url: &str) -> Option<(Vec<u8>, Vec<u8>, i64)> {
    let rest = url.trim().strip_prefix(MSG_PREFIX)?;
    let (g, rest) = rest.split_once('.')?;
    let (a, n) = rest.split_once('.')?;
    Some((unhex(g)?, unhex(a)?, n.parse().ok()?))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (s.len() % 2 == 1).then_some(()).map_or_else(
        || {
            (0..s.len() / 2)
                .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok())
                .collect()
        },
        |_| None,
    )
}

pub fn parse_invite_url(url: &str) -> Result<Invite, InviteError> {
    let body = url
        .trim()
        .strip_prefix(INVITE_PREFIX)
        .ok_or(InviteError::Prefix)?;
    if body.len() > MAX_INVITE * 2 {
        return Err(InviteError::Malformed("invite", "слишком длинная"));
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|_| InviteError::Encoding)?;
    let invite = Invite::decode(bytes.as_slice()).map_err(|_| InviteError::Encoding)?;
    check(&invite)?;
    Ok(invite)
}

/// Форма: версия, длины, имя, адреса.
fn check(invite: &Invite) -> Result<(), InviteError> {
    let bad = InviteError::Malformed;
    if invite.protocol_version != crate::PROTOCOL_VERSION {
        return Err(bad(
            "protocol_version",
            "эта сборка такой протокол не говорит",
        ));
    }
    if invite.account_pk.len() != 32 {
        return Err(bad("account_pk", "не 32 байта"));
    }
    if invite.name.chars().count() > 64 || invite.name.chars().any(char::is_control) {
        return Err(bad(
            "name",
            "длиннее 64 знаков или с управляющими символами",
        ));
    }
    if invite.credentials.is_empty() || invite.credentials.len() > MAX_ITEMS {
        return Err(bad("credentials", "нужно от 1 до 8"));
    }
    if invite.addresses.is_empty() || invite.addresses.len() > MAX_ITEMS {
        return Err(bad("addresses", "нужно от 1 до 8"));
    }
    if invite.addresses.iter().any(|a| !is_address(a)) {
        return Err(bad("addresses", "не «адрес:порт»"));
    }
    Ok(())
}

/// `host:port`: без пробелов и схемы, порт 1–65535; IPv6 — в квадратных скобках.
fn is_address(s: &str) -> bool {
    match s.rsplit_once(':') {
        Some((host, port)) => {
            !host.is_empty()
                && !host.contains("//")
                && !s.chars().any(char::is_whitespace)
                && s.len() <= 255
                && port.parse::<u16>().is_ok_and(|p| p > 0)
        }
        None => false,
    }
}

/// Приглашение целиком: каждый креденшел подписан корневым ключом из ссылки и
/// называет тот же AID. Возвращает AID приглашающего.
pub fn verify_invite(invite: &Invite) -> Result<[u8; 32], VerifyError> {
    let root: [u8; 32] = invite
        .account_pk
        .as_slice()
        .try_into()
        .map_err(|_| VerifyError::Malformed("account_pk", "не 32 байта"))?;
    for c in &invite.credentials {
        verify_credential(c, &root)?;
    }
    Ok(crate::preimage::aid(&root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodus::protocol::v1::DeviceCredential;
    use ed25519_dalek::{Signer, SigningKey};

    pub(crate) fn credential(root: &SigningKey, device: &SigningKey) -> DeviceCredential {
        let mut c = DeviceCredential {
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
        c
    }

    fn invite() -> Invite {
        let root = SigningKey::from_bytes(&[1; 32]);
        let device = SigningKey::from_bytes(&[2; 32]);
        Invite {
            protocol_version: crate::PROTOCOL_VERSION,
            name: "Алиса".into(),
            account_pk: root.verifying_key().to_bytes().to_vec(),
            credentials: vec![credential(&root, &device)],
            addresses: vec!["192.168.1.5:4880".into(), "[::1]:4880".into()],
            created_at_ms: 0,
        }
    }

    /// Круглый путь, ссылка без паддинга, около 400 знаков — сколько и выходит
    /// из одного креденшела с подписью.
    #[test]
    fn url_roundtrip() {
        let url = invite_url(&invite()).unwrap();
        let body = url.strip_prefix(INVITE_PREFIX).unwrap();
        assert!(!body.contains('=') && !body.contains('/'), "{body}");
        assert!(url.len() < 500, "{}", url.len());
        let back = parse_invite_url(&format!("  {url}\n")).unwrap();
        assert_eq!(back, invite());
        assert_eq!(
            verify_invite(&back).unwrap(),
            crate::preimage::aid(&SigningKey::from_bytes(&[1; 32]).verifying_key().to_bytes())
        );
    }

    /// Битая подпись, подменённый ключ устройства, чужой адрес, обрыв — отбраковываются.
    #[test]
    fn rejects_tampered_and_malformed() {
        let mut bad_sig = invite();
        bad_sig.credentials[0].signature[0] ^= 1;
        assert!(matches!(
            verify_invite(&bad_sig),
            Err(VerifyError::Signature)
        ));

        let mut other_root = invite();
        other_root.account_pk = [3; 32].to_vec();
        assert!(matches!(
            verify_invite(&other_root),
            Err(VerifyError::Malformed("aid", _))
        ));

        let mut no_addresses = invite();
        no_addresses.addresses.clear();
        assert!(invite_url(&no_addresses).is_err());
        let mut bad_addr = invite();
        bad_addr.addresses = vec!["nodus://x".into()];
        assert!(matches!(
            invite_url(&bad_addr),
            Err(InviteError::Malformed("addresses", _))
        ));
        let mut long_name = invite();
        long_name.name = "я".repeat(65);
        assert!(matches!(
            invite_url(&long_name),
            Err(InviteError::Malformed("name", _))
        ));

        let url = invite_url(&invite()).unwrap();
        assert!(matches!(
            parse_invite_url("https://evil"),
            Err(InviteError::Prefix)
        ));
        assert!(matches!(
            parse_invite_url("nodus://invite#!!!").unwrap_err(),
            InviteError::Encoding
        ));
        let truncated = &url[..url.len() - 12];
        assert!(parse_invite_url(truncated).is_err());
        let extended = format!("{url}AAAA");
        assert!(
            parse_invite_url(&extended).is_err(),
            "хвост отбраковывается"
        );
        for a in [
            "127.0.0.1:4880",
            "[::1]:4880",
            "host.local:1",
            "localhost:65535",
        ] {
            assert!(is_address(a), "{a}");
        }
        for a in [
            "",
            ":4880",
            "host:",
            "host:0",
            "host:65536",
            "a b:1",
            "http://h:1",
            "h",
        ] {
            assert!(!is_address(a), "{a}");
        }
    }
}
