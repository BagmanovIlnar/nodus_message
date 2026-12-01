//! Личность (baseline §3): корневой ключ аккаунта, AID, ключ устройства и
//! креденшел. Ключ устройства подписывает лист MLS (и конверты — с M3),
//! корневой — креденшел устройства. Ключи лежат в зашифрованной базе.

use crate::engine::Error;
use ed25519_dalek::{Signer, SigningKey};
use nodus_protocol::nodus::protocol::v1::DeviceCredential;
use nodus_protocol::{aid, device_credential, verify_credential};
use prost::Message;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

pub struct Identity {
    root: SigningKey,
    /// `SHA256("NODUS-AID-v1" ‖ открытый корневой ключ)`.
    pub aid: [u8; 32],
}

pub struct Device {
    pub id: [u8; 16],
    key: SigningKey,
    pub credential: DeviceCredential,
}

/// Что показывает окно настроек.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityInfo {
    pub name: String,
    pub short_id: String,
    pub fingerprint: String,
    pub device_id: String,
}

fn fixed<const N: usize>(bytes: &[u8], what: &str) -> Result<[u8; N], Error> {
    bytes
        .try_into()
        .map_err(|_| Error::Identity(format!("{what} в базе не {N} байт")))
}

fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|e| Error::Identity(e.to_string()))?;
    Ok(bytes)
}

impl Identity {
    /// Один аккаунт на базу: читается или создаётся при первом запуске. При
    /// чтении база сверяется: креденшел подписан нашим корневым ключом и ключ
    /// устройства в нём — наш.
    pub fn load_or_create(conn: &Connection) -> Result<(Self, Device), Error> {
        let stored = conn
            .query_row(
                "SELECT i.root_sk, d.device_id, d.device_sk, d.credential
                 FROM identity i JOIN devices d ON d.identity_id = i.id WHERE i.id = 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((root, device_id, device_sk, credential)) = stored else {
            return Self::create(conn);
        };
        let identity = Self {
            root: SigningKey::from_bytes(&fixed::<32>(&root, "корневой ключ")?),
            aid: [0; 32],
        };
        let identity = Self {
            aid: aid(&identity.public_key()),
            ..identity
        };
        let device = Device {
            id: fixed::<16>(&device_id, "device_id")?,
            key: SigningKey::from_bytes(&fixed::<32>(&device_sk, "ключ устройства")?),
            credential: DeviceCredential::decode(credential.as_slice())
                .map_err(|e| Error::Identity(format!("креденшел не читается: {e}")))?,
        };
        verify_credential(&device.credential, &identity.public_key()).map_err(|_| {
            Error::Identity("креденшел устройства не проходит проверку корневым ключом".into())
        })?;
        if device.credential.device_pk != device.public_key().to_vec() {
            return Err(Error::Identity(
                "ключ устройства не сходится с креденшлом".into(),
            ));
        }
        Ok((identity, device))
    }

    /// Новое устройство аккаунта с корнем `root_sk`: корневой ключ — заданный,
    /// ключ устройства — свежий, креденшел подписан корнем. Так появляется
    /// второе устройство (привязка, `--restore --new-device`) и так поднимается
    /// аккаунт после потери всех устройств по recovery key.
    /// Ключ устройства остаётся (его видело старое устройство при подтверждении
    /// привязки) — новым корнем подписан тот же креденшел.
    pub fn adopt_root(conn: &Connection, root_sk: &[u8; 32]) -> Result<(), Error> {
        let old = conn
            .query_row(
                "SELECT device_id, device_sk FROM devices WHERE identity_id = 1",
                [],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional()
            .map_err(|e| Error::Identity(e.to_string()))?;
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM devices", [])?;
        tx.execute("DELETE FROM identity", [])?;
        tx.commit()?;
        let device = old
            .map(|(id, sk)| -> Result<([u8; 16], SigningKey), Error> {
                Ok((
                    fixed::<16>(&id, "id устройства")?,
                    SigningKey::from_bytes(&fixed::<32>(&sk, "ключ устройства")?),
                ))
            })
            .transpose()?;
        Self::create_with_root(conn, SigningKey::from_bytes(root_sk), device)?;
        Ok(())
    }

    /// Корневой ключ, ключ устройства и креденшел, подписанный корневым.
    fn create(conn: &Connection) -> Result<(Self, Device), Error> {
        let root = SigningKey::from_bytes(&random::<32>()?);
        Self::create_with_root(conn, root, None)
    }

    fn create_with_root(
        conn: &Connection,
        root: SigningKey,
        device: Option<([u8; 16], SigningKey)>,
    ) -> Result<(Self, Device), Error> {
        let (device_id, key) = match device {
            Some((id, key)) => (id.to_vec(), key),
            None => (
                random::<16>()?.to_vec(),
                SigningKey::from_bytes(&random::<32>()?),
            ),
        };
        let mut credential = DeviceCredential {
            protocol_version: nodus_protocol::PROTOCOL_VERSION,
            aid: aid(&root.verifying_key().to_bytes()).to_vec(),
            device_id,
            device_pk: key.verifying_key().to_bytes().to_vec(),
            issued_at_s: crate::now_ms() as u64 / 1000,
            expiry_s: 0,
            serial: random::<16>()?.to_vec(),
            capabilities: 0,
            signature: vec![],
        };
        credential.signature = root
            .sign(&device_credential(&credential).map_err(|e| Error::Identity(e.to_string()))?)
            .to_bytes()
            .to_vec();
        verify_credential(&credential, &root.verifying_key().to_bytes())
            .map_err(|e| Error::Identity(e.to_string()))?;
        let now = crate::now_ms();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO identity (id, aid, root_sk, created_at) VALUES (1, ?1, ?2, ?3)",
            params![
                aid(&root.verifying_key().to_bytes()).to_vec(),
                root.to_bytes().to_vec(),
                now
            ],
        )?;
        tx.execute(
            "INSERT INTO devices (device_id, identity_id, device_sk, credential, created_at)
             VALUES (?1, 1, ?2, ?3, ?4)",
            params![
                credential.device_id,
                key.to_bytes().to_vec(),
                credential.encode_to_vec(),
                now
            ],
        )?;
        tx.commit()?;
        let aid = aid(&root.verifying_key().to_bytes());
        Ok((
            Self { root, aid },
            Device {
                id: credential.device_id.clone().try_into().unwrap(),
                key,
                credential,
            },
        ))
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.root.verifying_key().to_bytes()
    }
}

impl Device {
    /// Открытый ключ устройства — им подписан лист MLS в наших группах.
    pub fn public_key(&self) -> [u8; 32] {
        self.key.verifying_key().to_bytes()
    }

    /// Seed Ed25519 — личный ключ листа MLS.
    pub fn seed(&self) -> [u8; 32] {
        self.key.to_bytes()
    }
}

/// Короткий ID для показа: первые 8 байт AID четырьмя группами.
pub fn short_id(aid: &[u8]) -> String {
    let hex: Vec<String> = aid.iter().take(8).map(|b| format!("{b:02x}")).collect();
    (0..4)
        .map(|i| hex[i * 2..i * 2 + 2].concat())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Отпечаток: весь AID, восемь групп по 4 hex-символа.
pub fn fingerprint(aid: &[u8]) -> String {
    let hex: String = aid.iter().map(|b| format!("{b:02x}")).collect();
    (0..8)
        .map(|i| hex[i * 8..i * 8 + 8].to_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Код безопасности пары (baseline §3): одинаковый у обоих собеседников —
/// SHA-256 от двух AID в порядке возрастания, в том же виде, что отпечаток.
pub fn safety_code(me: &[u8], peer: &[u8]) -> String {
    let (a, b) = if me <= peer { (me, peer) } else { (peer, me) };
    let mut h = Sha256::new();
    h.update(b"NODUS-SAFETY-CODE-v1\0");
    h.update(a);
    h.update(b);
    let digest: [u8; 32] = h.finalize().into();
    fingerprint(&digest)
}

/// Ключ восстановления: корневой ключ аккаунта в 24 словах (BIP39, 256 бит) —
/// новый аккаунт с тем же корнем и тем же AID получается через `adopt_root`.
pub fn recovery_words(conn: &Connection) -> Result<String, Error> {
    let root: [u8; 32] = fixed::<32>(
        &conn
            .query_row("SELECT root_sk FROM identity", [], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .map_err(|e| Error::Identity(e.to_string()))?,
        "корень",
    )?;
    let mnemonic =
        bip39::Mnemonic::from_entropy(&root).map_err(|e| Error::Identity(e.to_string()))?;
    Ok(mnemonic.to_string())
}

/// Разобрать ключ восстановления (24 слова): корневой ключ.
pub fn parse_recovery_words(words: &str) -> Result<[u8; 32], Error> {
    let mnemonic = bip39::Mnemonic::parse_normalized(words)
        .map_err(|e| Error::Invalid(format!("ключ восстановления не читается: {e}")))?;
    let (entropy, len) = mnemonic.to_entropy_array();
    fixed::<32>(&entropy[..len], "корень")
}

/// Ссылка привязки нового устройства и одноразовый ключ старого к ней:
/// `nodus://device#<AID>.<открытый одноразовый ключ>[@<релей>]`. Корня в ссылке
/// нет: новое устройство просит доступ, старое подтверждает вручную и передаёт
/// корень, запечатанный на одноразовый ключ (привязка — `pair_key`).
#[derive(Clone)]
pub struct Pairing {
    pub aid: [u8; 32],
    pub esk: [u8; 32],
    pub epk: [u8; 32],
    /// Когда показали ссылку: жива 10 минут.
    pub at: std::time::Instant,
}

pub fn start_pairing(conn: &Connection, relay: Option<&str>) -> Result<(String, Pairing), Error> {
    let aid: [u8; 32] = fixed::<32>(
        &conn
            .query_row("SELECT aid FROM identity", [], |r| r.get::<_, Vec<u8>>(0))
            .map_err(|e| Error::Identity(e.to_string()))?,
        "AID",
    )?;
    let esk = random::<32>()?;
    let epk = PublicKey::from(&StaticSecret::from(esk)).to_bytes();
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let link = match relay {
        Some(r) => format!("nodus://device#{}.{}@{r}", hex(&aid), hex(&epk)),
        None => format!("nodus://device#{}.{}", hex(&aid), hex(&epk)),
    };
    Ok((
        link,
        Pairing {
            aid,
            esk,
            epk,
            at: std::time::Instant::now(),
        },
    ))
}

/// Что прочитало новое устройство из ссылки.
pub struct DeviceLink {
    pub aid: [u8; 32],
    pub epk: [u8; 32],
    pub relay: Option<String>,
}

pub fn parse_device_link(s: &str) -> Result<DeviceLink, Error> {
    let rest = s
        .strip_prefix("nodus://device#")
        .ok_or_else(|| Error::Invalid("это не ссылка привязки устройства".into()))?;
    let (keys, relay) = match rest.split_once('@') {
        Some((h, r)) => (h, Some(r.to_string())),
        None => (rest, None),
    };
    let (aid, epk) = keys
        .split_once('.')
        .ok_or_else(|| Error::Invalid("в ссылке привязки нет одноразового ключа".into()))?;
    let unhex = |h: &str, what: &str| -> Result<[u8; 32], Error> {
        if h.len() != 64 {
            return Err(Error::Invalid(format!("{what} в ссылке не читается")));
        }
        let mut out = Vec::with_capacity(32);
        for i in (0..h.len()).step_by(2) {
            out.push(
                u8::from_str_radix(h.get(i..i + 2).unwrap_or_default(), 16)
                    .map_err(|_| Error::Invalid(format!("{what} в ссылке не читается")))?,
            );
        }
        fixed::<32>(&out, what)
    };
    Ok(DeviceLink {
        aid: unhex(aid, "AID")?,
        epk: unhex(epk, "одноразовый ключ")?,
        relay,
    })
}

/// Ключ канала привязки: ECDH одноразовых ключей двух устройств; оба открытых
/// ключа и AID — в хэше, ключ уникален для пары устройств.
pub fn pair_key(esk: &[u8; 32], mine: &[u8; 32], theirs: &[u8; 32], aid: &[u8; 32]) -> [u8; 32] {
    let ss = StaticSecret::from(*esk)
        .diffie_hellman(&PublicKey::from(*theirs))
        .to_bytes();
    let (a, b) = ordered(mine, theirs);
    Sha256::new()
        .chain_update(b"NODUS-PAIR-v1\0")
        .chain_update(ss)
        .chain_update(a)
        .chain_update(b)
        .chain_update(aid)
        .finalize()
        .into()
}

/// Nonce канала привязки — из открытых одноразовых ключей (уникальна для пары).
pub fn pair_nonce(epk_a: &[u8; 32], epk_b: &[u8; 32]) -> [u8; 12] {
    let (a, b) = ordered(epk_a, epk_b);
    let h: [u8; 32] = Sha256::new()
        .chain_update(b"NODUS-PAIR-NONCE-v1")
        .chain_update(a)
        .chain_update(b)
        .finalize()
        .into();
    h[..12].try_into().expect("12 байт")
}

/// Пара ключей в порядке байтов — обе стороны считают одинаково.
fn ordered<'a>(a: &'a [u8; 32], b: &'a [u8; 32]) -> (&'a [u8; 32], &'a [u8; 32]) {
    if a < b { (a, b) } else { (b, a) }
}

/// 64 hex-знака → 32 байта.
pub fn unhex32(s: &str) -> Result<[u8; 32], Error> {
    if s.len() != 64 {
        return Err(Error::Invalid("ожидалось 64 hex-знака".into()));
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2).unwrap_or_default(), 16)
            .map_err(|_| Error::Invalid("hex не читается".into()))?;
    }
    Ok(out)
}

/// Корневой ключ аккаунта (для привязки: уходит новому устройству запечатанным).
pub fn root_secret(conn: &Connection) -> Result<[u8; 32], Error> {
    fixed::<32>(
        &conn
            .query_row("SELECT root_sk FROM identity", [], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .map_err(|e| Error::Identity(e.to_string()))?,
        "корень",
    )
}

/// Запечатать корень аккаунта ключом канала привязки.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], plain: &[u8]) -> Result<Vec<u8>, Error> {
    use chacha20poly1305::aead::{Aead, KeyInit};
    use chacha20poly1305::{ChaCha20Poly1305, Nonce};
    let cipher = ChaCha20Poly1305::new(key.into());
    cipher
        .encrypt(Nonce::from_slice(nonce), plain)
        .map_err(|_| Error::Invalid("не удалось запечатать корень".into()))
}

/// Распечатать корень аккаунта (ключ канала — `pair_key`).
pub fn unseal(key: &[u8; 32], nonce: &[u8; 12], sealed: &[u8]) -> Result<Vec<u8>, Error> {
    use chacha20poly1305::aead::{Aead, KeyInit};
    use chacha20poly1305::{ChaCha20Poly1305, Nonce};
    let cipher = ChaCha20Poly1305::new(key.into());
    cipher
        .decrypt(Nonce::from_slice(nonce), sealed)
        .map_err(|_| Error::Invalid("ключ привязки не подошёл".into()))
}

/// Ссылка приглашения от нашего имени: корневой ключ, креденшел устройства и
/// подсказки адресов. Действует, пока не сменится ключ устройства.
pub fn invite_link(conn: &Connection, name: &str, addresses: &[String]) -> Result<String, Error> {
    let (identity, device) = Identity::load_or_create(conn)?;
    let invite = nodus_protocol::nodus::protocol::v1::Invite {
        protocol_version: nodus_protocol::PROTOCOL_VERSION,
        name: name.to_owned(),
        account_pk: identity.public_key().to_vec(),
        credentials: vec![device.credential],
        addresses: addresses.to_vec(),
        created_at_ms: crate::now_ms() as u64,
    };
    nodus_protocol::invite_url(&invite).map_err(|e| Error::Identity(e.to_string()))
}

/// Сведения для окна настроек.
pub fn info(conn: &Connection) -> Result<IdentityInfo, Error> {
    let (identity, device) = Identity::load_or_create(conn)?;
    Ok(IdentityInfo {
        name: crate::mls::display_name(conn),
        short_id: short_id(&identity.aid),
        fingerprint: fingerprint(&identity.aid),
        device_id: short_id(&device.id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ключи создаются один раз, креденшел проверяется корневым ключом, AID
    /// считается по корневому, а не по ключу устройства.
    #[test]
    fn identity_is_stable_and_credential_verifies() {
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        let conn = storage.into_conn();
        let (a, da) = Identity::load_or_create(&conn).unwrap();
        let (b, db) = Identity::load_or_create(&conn).unwrap();
        assert_eq!(a.public_key(), b.public_key());
        assert_eq!(a.aid, b.aid);
        assert_eq!(da.id, db.id);
        assert_eq!(a.aid, nodus_protocol::aid(&a.public_key()));
        assert_ne!(a.public_key(), da.public_key());
        verify_credential(&da.credential, &a.public_key()).unwrap();
        assert_eq!(da.credential.device_pk, da.public_key().to_vec());
        assert_eq!(da.credential.aid, a.aid.to_vec());
        assert_eq!(
            short_id(&a.aid).len(),
            4 * 4 + 3,
            "четыре группы по четыре hex"
        );
        assert_eq!(fingerprint(&a.aid).split(' ').count(), 8);
        let info = info(&conn).unwrap();
        assert_eq!(info.short_id, short_id(&a.aid));

        // Код безопасности одинаков с обеих сторон и не зависит от порядка.
        let (b, _) = Identity::load_or_create(
            &crate::storage::Storage::open_in_memory()
                .unwrap()
                .into_conn(),
        )
        .unwrap();
        let code = safety_code(&a.aid, &b.aid);
        assert_eq!(code, safety_code(&b.aid, &a.aid));
        assert_eq!(code.split(' ').count(), 8);
        assert_ne!(code, safety_code(&a.aid, &a.aid));

        // Ссылка приглашения проходит проверку и называет наш AID и устройство.
        let url = invite_link(&conn, "Алиса", &["127.0.0.1:4880".to_owned()]).unwrap();
        let invite = nodus_protocol::parse_invite_url(&url).unwrap();
        assert_eq!(nodus_protocol::verify_invite(&invite).unwrap(), a.aid);
        assert_eq!(invite.credentials[0].device_pk, da.public_key().to_vec());
        assert_eq!(invite.name, "Алиса");
    }
}
