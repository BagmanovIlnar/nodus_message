//! STUN Binding (RFC 5389, минимум): релей отвечает на `Binding Request`
//! адресом отправителя (XOR‑MAPPED‑ADDRESS) — так клиент узнаёт свой внешний
//! адрес за NAT (server‑reflexive candidate) и пробивает дыру для звонка по UDP
//! (ADR‑031, M8). Только IPv4/IPv6, без атрибутов, без аутентификации: ответ
//! подписан не будет, но его подделка даёт лишь неверный адрес — звонок тогда
//! пойдёт по TCP, как раньше.
//! ponytail: без TURN — если у обоих symmetric NAT, медиа остаются в канале
//! чата (релей). Слушатель STUN — тот же порт, что TCP у релея.

use std::net::{IpAddr, SocketAddr};

const MAGIC: u32 = 0x2112_a442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const XOR_MAPPED: u16 = 0x0020;

/// `Binding Request` с случайным идентификатором транзакции.
pub fn binding_request() -> [u8; 20] {
    let mut req = [0u8; 20];
    req[..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    req[4..8].copy_from_slice(&MAGIC.to_be_bytes());
    getrandom::fill(&mut req[8..]).expect("случайный идентификатор STUN");
    req
}

/// Это `Binding Request` без атрибутов (допускаем атрибуты — игнорируем).
pub fn is_binding_request(msg: &[u8]) -> bool {
    msg.len() >= 20
        && u16::from_be_bytes([msg[0], msg[1]]) == BINDING_REQUEST
        && u32::from_be_bytes([msg[4], msg[5], msg[6], msg[7]]) == MAGIC
        && msg[8..20].iter().any(|&b| b != 0)
}

/// Ответ на `Binding Request`: тот же идентификатор, XOR‑MAPPED‑ADDRESS `peer`.
pub fn binding_response(req: &[u8], peer: SocketAddr) -> Vec<u8> {
    let (family, ip, port): (u8, [u8; 4], u16) = match peer.ip() {
        IpAddr::V4(v) => (0x01, v.octets(), peer.port()),
        IpAddr::V6(_) => return Vec::new(), // ponytail: IPv6 — когда появится
    };
    let mut attr = Vec::with_capacity(12);
    attr.extend_from_slice(&XOR_MAPPED.to_be_bytes());
    attr.extend_from_slice(&8u16.to_be_bytes());
    attr.push(0);
    attr.push(family);
    attr.extend_from_slice(&(port ^ (MAGIC >> 16) as u16).to_be_bytes());
    for (i, b) in ip.iter().enumerate() {
        attr.push(b ^ (MAGIC.to_be_bytes()[i]));
    }
    let mut out = Vec::with_capacity(20 + attr.len());
    out.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
    out.extend_from_slice(&(attr.len() as u16).to_be_bytes());
    out.extend_from_slice(&req[4..20]);
    out.extend_from_slice(&attr);
    out
}

/// Адрес из ответа `Binding Success` (XOR‑MAPPED‑ADDRESS), если транзакция совпадает.
pub fn mapped_address(resp: &[u8], req: &[u8]) -> Option<SocketAddr> {
    if resp.len() < 20
        || u16::from_be_bytes([resp[0], resp[1]]) != BINDING_SUCCESS
        || resp[4..20] != req[4..20]
    {
        return None;
    }
    let len = u16::from_be_bytes([resp[2], resp[3]]) as usize;
    let mut at = 20;
    while at + 4 <= (20 + len).min(resp.len()) {
        let (kind, alen) = (
            u16::from_be_bytes([resp[at], resp[at + 1]]),
            u16::from_be_bytes([resp[at + 2], resp[at + 3]]) as usize,
        );
        let body = resp.get(at + 4..at + 4 + alen)?;
        if kind == XOR_MAPPED && alen >= 8 && body[1] == 0x01 {
            let port = u16::from_be_bytes([body[2], body[3]]) ^ (MAGIC >> 16) as u16;
            let ip = IpAddr::V4(std::net::Ipv4Addr::from([
                body[4] ^ (MAGIC >> 24) as u8,
                body[5] ^ (MAGIC >> 16) as u8,
                body[6] ^ (MAGIC >> 8) as u8,
                body[7] ^ MAGIC as u8,
            ]));
            return Some(SocketAddr::new(ip, port));
        }
        at += 4 + alen + (4 - alen % 4) % 4;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Запрос → ответ с адресом отправителя → адрес разбирается; чужой ответ
    /// и мусор отбрасываются.
    #[test]
    fn binding_roundtrip() {
        let req = binding_request();
        assert!(is_binding_request(&req));
        assert!(!is_binding_request(b"GET / HTTP/1.1\r\n\r\n"));
        let peer: SocketAddr = "203.0.113.7:48123".parse().unwrap();
        let resp = binding_response(&req, peer);
        assert_eq!(mapped_address(&resp, &req), Some(peer));
        let other = binding_request();
        assert_eq!(mapped_address(&resp, &other), None, "чужая транзакция");
        assert_eq!(mapped_address(&resp[..resp.len() - 1], &req), None);
        let v6: SocketAddr = "[2001:db8::1]:5".parse().unwrap();
        assert!(binding_response(&req, v6).is_empty());
    }
}
