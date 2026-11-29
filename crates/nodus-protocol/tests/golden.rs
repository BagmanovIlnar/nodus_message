//! Золотые векторы (NWP §19, baseline §4): детерминированные тестовые ключи,
//! канонические preimage и подписи. `vectors/v1.json` пересоздаётся командой
//! `cargo test -p nodus-protocol -- --ignored regenerate`; другая реализация
//! должна получить те же байты по тем же полям.
use ed25519_dalek::{Signer, SigningKey};
use nodus_protocol::nodus::protocol::v1::*;
use nodus_protocol::{self as proto, VerifyError};
use prost::Message;
use serde::{Deserialize, Serialize};
use sha2::Digest;

/// Тестовые ключи, не для производства.
const ROOT_SEED: [u8; 32] = [0x11; 32];
const DEVICE_SEED: [u8; 32] = [0x22; 32];
const OTHER_DEVICE_SEED: [u8; 32] = [0x33; 32];

fn pk(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

fn sign(seed: &[u8; 32], preimage: &[u8]) -> Vec<u8> {
    SigningKey::from_bytes(seed)
        .sign(preimage)
        .to_bytes()
        .to_vec()
}

fn credential(seed: &[u8; 32], serial: u8) -> DeviceCredential {
    let mut c = DeviceCredential {
        protocol_version: 1,
        aid: proto::aid(&pk(&ROOT_SEED)).to_vec(),
        device_id: vec![0x44; 16],
        device_pk: pk(seed).to_vec(),
        issued_at_s: 1_700_000_000,
        expiry_s: 0,
        serial: vec![serial; 16],
        capabilities: 0,
        signature: vec![],
    };
    c.signature = sign(&ROOT_SEED, &proto::device_credential(&c).unwrap());
    c
}

fn header() -> EnvelopeHeader {
    EnvelopeHeader {
        protocol_version: 1,
        envelope_id: vec![0x55; 16],
        sender_aid: proto::aid(&pk(&ROOT_SEED)).to_vec(),
        sender_device_id: vec![0x44; 16],
        created_at_ms: 1_700_000_000_123,
        expires_at_ms: 1_700_000_000_123 + 86_400_000,
        recipient_kind: RecipientKind::RecipientDirect as i32,
        recipient_id: vec![0x66; 32],
        payload_kind: PayloadKind::PayloadMlsMessage as i32,
        payload_length: 5,
        payload_hash: vec![],
        flags: 0,
    }
}

fn envelope() -> Envelope {
    let mut h = header();
    let payload = b"hello".to_vec();
    h.payload_hash = sha2::Sha256::digest(&payload).to_vec();
    Envelope {
        signature: sign(&DEVICE_SEED, &proto::envelope(&h).unwrap()),
        header: Some(h),
        payload,
    }
}

fn hello(seed: &[u8; 32], serial: u8, nonce: u8, connection: u8, features: &[&str]) -> Hello {
    let mut h = Hello {
        version_min: 1,
        version_max: 1,
        aid: proto::aid(&pk(&ROOT_SEED)).to_vec(),
        device_id: vec![0x44; 16],
        credential: Some(credential(seed, serial)),
        revocations_digest: vec![0; 32],
        features: features.iter().map(|s| s.to_string()).collect(),
        max_envelope: proto::MAX_ENVELOPE_PAYLOAD as u32,
        max_frame: nodus_protocol::framing::MAX_FRAME as u32,
        nonce: vec![nonce; 32],
        timestamp_ms: 1_700_000_000_456,
        connection_id: vec![connection; 16],
        signature: vec![],
    };
    h.signature = sign(seed, &proto::hello(&h).unwrap());
    h
}

fn revocation() -> DeviceRevocation {
    let mut r = DeviceRevocation {
        aid: proto::aid(&pk(&ROOT_SEED)).to_vec(),
        device_id: vec![0x44; 16],
        serial: vec![0x02; 16],
        revoked_at_s: 1_700_000_100,
        reason_code: 1,
        signature: vec![],
    };
    r.signature = sign(&ROOT_SEED, &proto::device_revocation(&r).unwrap());
    r
}

#[derive(Serialize, Deserialize)]
struct Signed {
    /// Protobuf-байты сообщения.
    message: String,
    preimage: String,
    signature: String,
}

#[derive(Serialize, Deserialize)]
struct Vectors {
    comment: String,
    root_pk: String,
    credential: Signed,
    envelope: Signed,
    hello: Signed,
    challenge: Signed,
    revocation: Signed,
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn signed(message: &impl Message, preimage: &[u8], signature: &[u8]) -> Signed {
    Signed {
        message: hex(&message.encode_to_vec()),
        preimage: hex(preimage),
        signature: hex(signature),
    }
}

const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/v1.json");

fn write_vectors() -> Vectors {
    let env = envelope();
    let ini = hello(
        &DEVICE_SEED,
        0x01,
        0xAA,
        0x01,
        &["mls_v1", "delivery_receipts_v1"],
    );
    let res = hello(&OTHER_DEVICE_SEED, 0x02, 0xBB, 0x02, &["mls_v1"]);
    let rev = revocation();
    Vectors {
        comment: "Тестовые ключи, не для производства: root seed = 0x11×32, устройства = 0x22×32 и 0x33×32. Пересоздаёт `cargo test -p nodus-protocol -- --ignored regenerate`.".into(),
        root_pk: hex(&pk(&ROOT_SEED)),
        credential: signed(ini.credential.as_ref().unwrap(), &proto::device_credential(ini.credential.as_ref().unwrap()).unwrap(), &ini.credential.as_ref().unwrap().signature),
        envelope: signed(&env, &proto::envelope(env.header.as_ref().unwrap()).unwrap(), &env.signature),
        hello: signed(&ini, &proto::hello(&ini).unwrap(), &ini.signature),
        challenge: Signed {
            message: String::new(),
            preimage: hex(&proto::challenge(&ini, &res).unwrap()),
            signature: hex(&sign(&OTHER_DEVICE_SEED, &proto::challenge(&ini, &res).unwrap())),
        },
        revocation: signed(&rev, &proto::device_revocation(&rev).unwrap(), &rev.signature),
    }
}

/// Пересоздаёт файл векторов; изменения сверяются в код-ревью.
#[test]
#[ignore]
fn regenerate() {
    std::fs::write(
        PATH,
        serde_json::to_string_pretty(&write_vectors()).unwrap() + "\n",
    )
    .unwrap();
}

#[test]
fn golden_vectors() {
    let v: Vectors = serde_json::from_str(include_str!("vectors/v1.json")).unwrap();
    assert!(v.comment.contains("не для производства"));
    assert_eq!(v.root_pk, hex(&pk(&ROOT_SEED)));
    assert_eq!(write_vectors().comment, v.comment);

    // Креденшел: те же байты preimage, подпись корневого ключа верна.
    let c = DeviceCredential::decode(&*unhex(&v.credential.message)).unwrap();
    assert_eq!(
        hex(&proto::device_credential(&c).unwrap()),
        v.credential.preimage
    );
    assert!(
        proto::device_credential(&c)
            .unwrap()
            .starts_with(b"NODUS-DEVICE-CREDENTIAL-v1\0")
    );
    proto::verify_credential(&c, &pk(&ROOT_SEED)).unwrap();

    // Конверт.
    let e = Envelope::decode(&*unhex(&v.envelope.message)).unwrap();
    let h = e.header.as_ref().unwrap();
    assert_eq!(
        (h.created_at_ms, h.payload_length, e.payload.as_slice()),
        (1_700_000_000_123, 5, b"hello".as_slice())
    );
    assert_eq!(hex(&proto::envelope(h).unwrap()), v.envelope.preimage);
    assert!(
        proto::envelope(h)
            .unwrap()
            .starts_with(b"NODUS-ENVELOPE-SIGN-v1\0")
    );
    proto::verify_envelope(&e, &pk(&DEVICE_SEED)).unwrap();

    // Hello и вызов.
    let ini = Hello::decode(&*unhex(&v.hello.message)).unwrap();
    assert_eq!(hex(&proto::hello(&ini).unwrap()), v.hello.preimage);
    assert!(proto::hello(&ini).unwrap().starts_with(b"NODUS-HELLO-v1\0"));
    proto::verify_hello(&ini, &pk(&DEVICE_SEED)).unwrap();
    let res = hello(&OTHER_DEVICE_SEED, 0x02, 0xBB, 0x02, &["mls_v1"]);
    assert_eq!(
        hex(&proto::challenge(&ini, &res).unwrap()),
        v.challenge.preimage
    );
    proto::verify_challenge(
        &unhex(&v.challenge.signature),
        &ini,
        &res,
        &pk(&OTHER_DEVICE_SEED),
    )
    .unwrap();

    // Отзыв.
    let r = DeviceRevocation::decode(&*unhex(&v.revocation.message)).unwrap();
    assert_eq!(
        hex(&proto::device_revocation(&r).unwrap()),
        v.revocation.preimage
    );
    proto::verify_revocation(&r, &pk(&ROOT_SEED)).unwrap();
}

/// Негативные случаи из baseline §4: чужой домен, переставленные поля, обрезанная
/// подпись, неверные длины, чужой ключ.
#[test]
fn negative_envelope() {
    let good = envelope();
    let pre = proto::envelope(good.header.as_ref().unwrap()).unwrap();

    let check = |e: Envelope, key: &[u8; 32], want: &str| {
        let err = proto::verify_envelope(&e, key).unwrap_err().to_string();
        assert!(err.contains(want), "{want}: {err}");
    };

    // Чужой домен.
    let mut e = good.clone();
    e.signature = sign(
        &DEVICE_SEED,
        &[b"NODUS-ENVELOPE-SIGN-v2\0".as_slice(), &pre[24..]].concat(),
    );
    check(e, &pk(&DEVICE_SEED), "подпись неверна");

    // Переставленные поля: created_at и expires_at (байты 66..82) поменяли местами.
    let mut swapped = pre.clone();
    let (a, b) = (pre[66..74].to_vec(), pre[74..82].to_vec());
    swapped[66..74].copy_from_slice(&b);
    swapped[74..82].copy_from_slice(&a);
    e = good.clone();
    e.signature = sign(&DEVICE_SEED, &swapped);
    check(e, &pk(&DEVICE_SEED), "подпись неверна");

    // Обрезанная и удлинённая подпись.
    e = good.clone();
    e.signature.truncate(63);
    check(e, &pk(&DEVICE_SEED), "signature");
    e = good.clone();
    e.signature.push(0);
    check(e, &pk(&DEVICE_SEED), "signature");

    // Чужой ключ устройства.
    check(good.clone(), &pk(&OTHER_DEVICE_SEED), "подпись неверна");

    // Неверные длины и значения полей.
    for (field, fix) in [
        (
            "sender_aid",
            Box::new(|h: &mut EnvelopeHeader| h.sender_aid.truncate(31))
                as Box<dyn Fn(&mut EnvelopeHeader)>,
        ),
        ("envelope_id", Box::new(|h| h.envelope_id.push(0))),
        (
            "recipient_id",
            Box::new(|h| h.recipient_kind = RecipientKind::RecipientGroup as i32),
        ),
        (
            "recipient_kind",
            Box::new(|h| h.recipient_kind = RecipientKind::RecipientUnspecified as i32),
        ),
        ("payload_kind", Box::new(|h| h.payload_kind = 99)),
        (
            "protocol_version",
            Box::new(|h| h.protocol_version = 70_000),
        ),
        ("payload_length", Box::new(|h| h.payload_length = 6)),
        (
            "payload_length",
            Box::new(|h| h.payload_length = proto::MAX_ENVELOPE_PAYLOAD as u32 + 1),
        ),
        (
            "payload_hash",
            Box::new(|h| {
                h.payload_hash[0] ^= 1;
            }),
        ),
    ] {
        e = good.clone();
        fix(e.header.as_mut().unwrap());
        check(e, &pk(&DEVICE_SEED), field);
    }
    e = good.clone();
    e.header = None;
    check(e, &pk(&DEVICE_SEED), "header");
}

#[test]
fn negative_credential_hello_revocation() {
    let c = credential(&DEVICE_SEED, 0x01);
    // Креденшел другого аккаунта под чужим корневым ключом.
    let err = proto::verify_credential(&c, &pk(&DEVICE_SEED)).unwrap_err();
    assert!(err.to_string().contains("aid"), "{err}");
    // Подпись не того корневого ключа, но AID подогнан.
    let mut other = credential(&DEVICE_SEED, 0x01);
    other.aid = proto::aid(&pk(&DEVICE_SEED)).to_vec();
    assert!(matches!(
        proto::verify_credential(&other, &pk(&DEVICE_SEED)),
        Err(VerifyError::Signature)
    ));
    // Испорченное поле после подписания.
    let mut c2 = c.clone();
    c2.device_id[0] ^= 1;
    assert!(matches!(
        proto::verify_credential(&c2, &pk(&ROOT_SEED)),
        Err(VerifyError::Signature)
    ));

    let ini = hello(&DEVICE_SEED, 0x01, 0xAA, 0x01, &["mls_v1"]);
    // Порядок и повторы возможностей не меняют preimage; регистр — ошибка.
    let reordered = hello(&DEVICE_SEED, 0x01, 0xAA, 0x01, &["mls_v1", "mls_v1"]);
    assert_eq!(
        proto::hello(&ini).unwrap(),
        proto::hello(&reordered).unwrap()
    );
    let mut bad = ini.clone();
    bad.features = vec!["MLS_V1".into()];
    assert!(proto::hello(&bad).is_err());
    let mut bad = ini.clone();
    bad.nonce.truncate(31);
    assert!(proto::hello(&bad).is_err());
    bad = ini.clone();
    bad.credential = None;
    assert!(proto::hello(&bad).is_err());
    // Вызов не того устройства.
    let res = hello(&OTHER_DEVICE_SEED, 0x02, 0xBB, 0x02, &["mls_v1"]);
    let sig = sign(&DEVICE_SEED, &proto::challenge(&ini, &res).unwrap());
    assert!(matches!(
        proto::verify_challenge(&sig, &ini, &res, &pk(&OTHER_DEVICE_SEED)),
        Err(VerifyError::Signature)
    ));
    // Стороны поменяли местами — транскрипт другой.
    assert!(matches!(
        proto::verify_challenge(
            &sign(&OTHER_DEVICE_SEED, &proto::challenge(&ini, &res).unwrap()),
            &res,
            &ini,
            &pk(&OTHER_DEVICE_SEED)
        ),
        Err(VerifyError::Signature)
    ));

    let r = revocation();
    assert!(matches!(
        proto::verify_revocation(&r, &pk(&DEVICE_SEED)),
        Err(VerifyError::Malformed("aid", _))
    ));
}

/// Подпись по одному и тому же preimage не зависит от сериализации protobuf:
/// неизвестное поле не меняет проверку.
#[test]
fn protobuf_wire_bytes_are_not_signed() {
    use prost::encoding::{WireType, encode_key};
    let mut e = envelope();
    let mut wire = e.encode_to_vec();
    let mut unknown = Vec::new();
    encode_key(15, WireType::LengthDelimited, &mut unknown);
    prost::encoding::encode_varint(b"ignored".len() as u64, &mut unknown);
    unknown.extend_from_slice(b"ignored");
    // Неизвестное поле внутри header.
    let pos =
        1 + prost::encoding::encoded_len_varint(e.header.as_ref().unwrap().encoded_len() as u64)
            as usize;
    let header_len = e.header.as_ref().unwrap().encoded_len();
    let mut hwire = wire[pos..pos + header_len].to_vec();
    hwire.extend(unknown);
    wire.splice(pos..pos + header_len, hwire.iter().copied());
    // Пересобрать длину поля header.
    let mut out = Vec::new();
    encode_key(1, WireType::LengthDelimited, &mut out);
    prost::encoding::encode_varint(hwire.len() as u64, &mut out);
    out.extend(hwire);
    out.extend(wire[pos + header_len..].iter().copied());
    e = Envelope::decode(&out[..]).unwrap();
    proto::verify_envelope(&e, &pk(&DEVICE_SEED)).unwrap();
}
