//! Резервная копия профиля (M9): файл базы целиком (он и так шифрован ключом из
//! ключевницы) и сам этот ключ — одним пакетом под паролем: ключ из пароля
//! (SHA‑256 по кругу, 200 000 итераций, соль) и ChaCha20‑Poly1305. Так копию
//! можно увезти на другую машину: там `restore` кладёт базу на место, а ключ —
//! в ключевницу.
//! ponytail: без Argon2 (лишняя зависимость) — когда появится, сменить
//! `derive_key`; история файлов‑вложений в копию не входит (они в своей папке).

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};

pub const HEADER: &[u8] = b"NODUS-BACKUP1";
const ITERATIONS: u32 = 200_000;
type Salt = [u8; 16];

/// Ключ пакета из пароля и соли.
pub fn derive_key(passphrase: &str, salt: &Salt) -> [u8; 32] {
    let mut h: [u8; 32] = Sha256::digest(salt).into();
    for _ in 0..ITERATIONS {
        let mut hasher = Sha256::new();
        hasher.update(h);
        hasher.update(passphrase.as_bytes());
        hasher.update(salt);
        h = hasher.finalize().into();
    }
    h
}

/// Пакет копии: заголовок, соль, nonce, шифротекст `ключ базы ‖ файл базы`.
pub fn export(db_key: &[u8; 32], db_bytes: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
    let (mut salt, mut nonce) = ([0u8; 16], [0u8; 12]);
    getrandom::fill(&mut salt).map_err(|e| e.to_string())?;
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let key = derive_key(passphrase, &salt);
    let mut plain = db_key.to_vec();
    plain.extend_from_slice(db_bytes);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), plain.as_ref())
        .map_err(|e| format!("шифрование копии: {e}"))?;
    let mut out = Vec::with_capacity(HEADER.len() + 28 + ct.len());
    out.extend_from_slice(HEADER);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Разобрать копию: (`ключ базы`, `файл базы`). Неверный пароль — ошибка.
pub fn restore(bytes: &[u8], passphrase: &str) -> Result<([u8; 32], Vec<u8>), String> {
    let salt_at = HEADER.len();
    let nonce_at = salt_at + 16;
    let ct_at = nonce_at + 12;
    if bytes.len() < ct_at + 16 + 32 || &bytes[..salt_at] != HEADER {
        return Err("это не резервная копия Nodus".into());
    }
    let mut salt: Salt = [0u8; 16];
    salt.copy_from_slice(&bytes[salt_at..nonce_at]);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&bytes[nonce_at..ct_at]);
    let key = derive_key(passphrase, &salt);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    let plain = cipher
        .decrypt(Nonce::from_slice(&nonce), &bytes[ct_at..])
        .map_err(|_| "неверный пароль или копия повреждена".to_string())?;
    let mut db_key = [0u8; 32];
    db_key.copy_from_slice(&plain[..32]);
    Ok((db_key, plain[32..].to_vec()))
}

/// Восстановить профиль из файла копии: база — на место профиля, ключ — в
/// ключевницу. Открывать базу — следующим запуском.
pub fn restore_file(
    file: &std::path::Path,
    passphrase: &str,
    profile: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    let bytes = std::fs::read(file).map_err(|e| format!("копия не читается: {e}"))?;
    let (key, db) = restore(&bytes, passphrase)?;
    let path = crate::storage::default_db_path(profile).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // Сначала ключ: база без ключа — не база.
    crate::key::set_db_key(profile, &key).map_err(|e| e.to_string())?;
    std::fs::write(&path, db).map_err(|e| format!("база не записана: {e}"))?;
    for ext in ["wal", "shm"] {
        let _ = std::fs::remove_file(path.with_extension(format!("db.{ext}")));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_roundtrip_and_wrong_passphrase() {
        let (db_key, db) = ([7u8; 32], vec![1, 2, 3, 4, 5]);
        let file = export(&db_key, &db, "пароль").unwrap();
        assert_eq!(&file[..HEADER.len()], HEADER);
        let (key, bytes) = restore(&file, "пароль").unwrap();
        assert_eq!((key, bytes.as_slice()), (db_key, db.as_slice()));
        assert!(
            restore(&file, "не пароль")
                .unwrap_err()
                .contains("неверный пароль")
        );
        let mut broken = file.clone();
        let last = broken.len() - 1;
        broken[last] ^= 1;
        assert!(restore(&broken, "пароль").is_err());
        assert!(restore(b"PNG", "пароль").is_err());
        // Одинаковый пароль — разные копии (соль и nonce случайные).
        assert_ne!(export(&db_key, &db, "пароль").unwrap(), file);
    }
}
