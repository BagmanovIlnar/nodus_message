//! Ключ базы — 32 случайных байта в системной ключевнице (ADR-009).
//! Повреждённый ключ не пересоздаётся молча: это означало бы потерю всех данных.

use crate::engine::Error;
use keyring::Entry;

const SERVICE: &str = "nodus";
/// Профиль (`--profile`) получает свою запись; `None` — база по умолчанию.
pub fn db_key(profile: Option<&str>) -> Result<[u8; 32], Error> {
    let keychain = |e: keyring::Error| Error::Keychain(e.to_string());
    let user = format!(
        "db-key{}",
        profile.map(|p| format!("-{p}")).unwrap_or_default()
    );
    let entry = Entry::new(SERVICE, &user).map_err(keychain)?;
    // В keyring 4 отсутствующая запись — ошибка `NoEntry`, а не `None`.
    match entry.get_password() {
        Ok(hex) => decode(&hex),
        Err(keyring::Error::NoEntry) => {
            let mut key = [0u8; 32];
            getrandom::fill(&mut key).map_err(|e| Error::Keychain(e.to_string()))?;
            entry.set_password(&encode(&key)).map_err(keychain)?;
            Ok(key)
        }
        Err(e) => Err(keychain(e)),
    }
}

/// Записать ключ базы в ключевницу (восстановление из копии).
pub fn set_db_key(profile: Option<&str>, key: &[u8; 32]) -> Result<(), Error> {
    let user = format!(
        "db-key{}",
        profile.map(|p| format!("-{p}")).unwrap_or_default()
    );
    let entry = Entry::new(SERVICE, &user).map_err(|e| Error::Keychain(e.to_string()))?;
    entry
        .set_password(&encode(key))
        .map_err(|e| Error::Keychain(e.to_string()))
}

fn encode(key: &[u8; 32]) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode(hex: &str) -> Result<[u8; 32], Error> {
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(Error::Keychain("ключ в ключевнице повреждён".into()));
    }
    let bytes: Result<Vec<u8>, _> = (0..32)
        .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16))
        .collect();
    let v = bytes.map_err(|_| Error::Keychain("ключ в ключевнице повреждён".into()))?;
    let mut key = [0u8; 32];
    key.copy_from_slice(&v);
    Ok(key)
}
