//! Резервная копия профиля (M9): файл базы целиком (он и так шифрован ключом из
//! ключевницы) и сам этот ключ — одним пакетом под паролем: ключ из пароля
//! (Argon2id, 64 МиБ, 3 прохода, соль) и ChaCha20‑Poly1305. Так копию можно
//! увезти на другую машину: там `restore` кладёт базу на место, а ключ — в
//! ключевницу. С `NODUS-BACKUP3` — Argon2id; `NODUS-BACKUP2`/V1 (ключ —
//! SHA‑256 по кругу, 200 000 итераций) читаются тоже; со второй версии в копии
//! и папка вложений (файлы и так лежат шифрованными — ключи в базе).

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};

pub const HEADER: &[u8] = b"NODUS-BACKUP1";
pub const HEADER2: &[u8] = b"NODUS-BACKUP2";
pub const HEADER3: &[u8] = b"NODUS-BACKUP3";
const ITERATIONS: u32 = 200_000;
type Salt = [u8; 16];
/// Файлы вложений копии: имя в папке `files` → байты (уже шифрованные).
pub type Files = Vec<(String, Vec<u8>)>;

/// Ключ пакета из пароля и соли: Argon2id (64 МиБ, 3 прохода) — медленно
/// нарочно, по 0,2–0,3 с на машине сборки.
pub fn derive_key(passphrase: &str, salt: &Salt) -> Result<[u8; 32], String> {
    let params = Params::new(64 * 1024, 3, 1, Some(32)).map_err(|e| e.to_string())?;
    let a2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = [0u8; 32];
    a2.hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .map_err(|e| format!("Argon2id: {e}"))?;
    Ok(key)
}

/// Ключ старых копий (V1/V2): SHA‑256 по кругу 200 000 раз — только для чтения.
fn derive_key_legacy(passphrase: &str, salt: &Salt) -> [u8; 32] {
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

/// Пакет копии: `ключ базы ‖ u64 длина базы ‖ база ‖ n × (u16 длина имени ‖ имя ‖
/// u64 длина ‖ файл)` — всё под паролем; `files` — папка вложений.
pub fn export(
    db_key: &[u8; 32],
    db_bytes: &[u8],
    files: &[(String, Vec<u8>)],
    passphrase: &str,
) -> Result<Vec<u8>, String> {
    let (mut salt, mut nonce) = ([0u8; 16], [0u8; 12]);
    getrandom::fill(&mut salt).map_err(|e| e.to_string())?;
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let key = derive_key(passphrase, &salt)?;
    let mut plain = db_key.to_vec();
    plain.extend_from_slice(&(db_bytes.len() as u64).to_le_bytes());
    plain.extend_from_slice(db_bytes);
    for (name, bytes) in files {
        plain.extend_from_slice(&(name.len() as u16).to_le_bytes());
        plain.extend_from_slice(name.as_bytes());
        plain.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        plain.extend_from_slice(bytes);
    }
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), plain.as_ref())
        .map_err(|e| format!("шифрование копии: {e}"))?;
    let mut out = Vec::with_capacity(HEADER3.len() + 28 + ct.len());
    out.extend_from_slice(HEADER3);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Разобрать копию: (`ключ базы`, `файл базы`, `вложенные файлы`). Неверный
/// пароль — ошибка. V2 и V1 (без вложений) читаются тоже.
pub fn restore(bytes: &[u8], passphrase: &str) -> Result<([u8; 32], Vec<u8>, Files), String> {
    let salt_at = if bytes.starts_with(HEADER3) {
        HEADER3.len()
    } else if bytes.starts_with(HEADER2) {
        HEADER2.len()
    } else if bytes.starts_with(HEADER) {
        HEADER.len()
    } else {
        return Err("это не резервная копия Nodus".into());
    };
    let nonce_at = salt_at + 16;
    let ct_at = nonce_at + 12;
    if bytes.len() < ct_at + 16 + 32 {
        return Err("это не резервная копия Nodus".into());
    }
    let mut salt: Salt = [0u8; 16];
    salt.copy_from_slice(&bytes[salt_at..nonce_at]);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&bytes[nonce_at..ct_at]);
    let key = if bytes.starts_with(HEADER3) {
        derive_key(passphrase, &salt)?
    } else {
        derive_key_legacy(passphrase, &salt)
    };
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    let plain = cipher
        .decrypt(Nonce::from_slice(&nonce), &bytes[ct_at..])
        .map_err(|_| "неверный пароль или копия повреждена".to_string())?;
    let mut db_key = [0u8; 32];
    db_key.copy_from_slice(&plain[..32]);
    let (db, files) = if bytes.starts_with(HEADER) {
        // V1: дальше — только файл базы.
        (plain[32..].to_vec(), Vec::new())
    } else {
        fn take<'a>(plain: &'a [u8], at: &mut usize, n: usize) -> Result<&'a [u8], String> {
            let s = plain
                .get(*at..*at + n)
                .ok_or_else(|| "копия повреждена".to_owned())?;
            *at += n;
            Ok(s)
        }
        let mut at = 32;
        let db_len =
            u64::from_le_bytes(take(&plain, &mut at, 8)?.try_into().expect("8 байт")) as usize;
        let db = take(&plain, &mut at, db_len)?.to_vec();
        let mut files = Vec::new();
        while at < plain.len() {
            let n =
                u16::from_le_bytes(take(&plain, &mut at, 2)?.try_into().expect("2 байта")) as usize;
            let name = String::from_utf8(take(&plain, &mut at, n)?.to_vec())
                .map_err(|_| "имя файла в копии".to_owned())?;
            let len =
                u64::from_le_bytes(take(&plain, &mut at, 8)?.try_into().expect("8 байт")) as usize;
            files.push((name, take(&plain, &mut at, len)?.to_vec()));
        }
        (db, files)
    };
    Ok((db_key, db, files))
}

/// Каталог вложений профиля — рядом с базой, как их открывает приложение.
pub fn files_dir_of(db_path: &std::path::Path) -> std::path::PathBuf {
    db_path
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("files")
}

/// Все файлы вложений профиля (имя → байты) для копии.
pub fn read_files(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "bin"))
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            std::fs::read(e.path()).ok().map(|bytes| (name, bytes))
        })
        .collect()
}

/// Восстановить профиль из файла копии: база — на место профиля, ключ — в
/// ключевницу. Открывать базу — следующим запуском.
pub fn restore_file(
    file: &std::path::Path,
    passphrase: &str,
    profile: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    let bytes = std::fs::read(file).map_err(|e| format!("копия не читается: {e}"))?;
    let (key, db, files) = restore(&bytes, passphrase)?;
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
    if !files.is_empty() {
        let dir = files_dir_of(&path);
        std::fs::create_dir_all(&dir).map_err(|e| format!("каталог вложений: {e}"))?;
        for (name, bytes) in files {
            let safe = std::path::Path::new(&name)
                .file_name()
                .is_some_and(|f| f == std::ffi::OsStr::new(&name));
            if !safe {
                continue;
            }
            std::fs::write(dir.join(&name), bytes).map_err(|e| format!("вложение {name}: {e}"))?;
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_roundtrip_and_wrong_passphrase() {
        let (db_key, db) = ([7u8; 32], vec![1, 2, 3, 4, 5]);
        let files = vec![
            ("ab01.bin".to_owned(), vec![9; 300]),
            ("cd02.bin".to_owned(), vec![]),
        ];
        let file = export(&db_key, &db, &files, "пароль").unwrap();
        assert_eq!(&file[..HEADER3.len()], HEADER3);
        let (key, bytes, got) = restore(&file, "пароль").unwrap();
        assert_eq!((key, bytes.as_slice()), (db_key, db.as_slice()));
        assert!(got == files, "вложения едут в копии");
        // V2 (SHA‑256 вместо Argon2id, с вложениями) — читается.
        let v2 = export_v2(&db_key, &db, &files, "пароль").unwrap();
        assert_eq!(&v2[..HEADER2.len()], HEADER2);
        let (key, bytes, got) = restore(&v2, "пароль").unwrap();
        assert!(key == db_key && bytes == db && got == files, "V2 читается");
        // V1 без вложений — по-прежнему читается.
        let (key, bytes, got) =
            restore(&export_v1(&db_key, &db, "пароль").unwrap(), "пароль").unwrap();
        assert_eq!(
            (key, bytes.as_slice(), got.len()),
            (db_key, db.as_slice(), 0)
        );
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
        assert_ne!(export(&db_key, &db, &files, "пароль").unwrap(), file);
    }

    /// Пакет старого формата (V1: ключ ‖ база), как писали до вложений.
    fn export_v1(db_key: &[u8; 32], db_bytes: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
        use chacha20poly1305::aead::Aead;
        let (mut salt, mut nonce) = ([0u8; 16], [0u8; 12]);
        getrandom::fill(&mut salt).map_err(|e| e.to_string())?;
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let mut plain = db_key.to_vec();
        plain.extend_from_slice(db_bytes);
        let ct = ChaCha20Poly1305::new(Key::from_slice(&derive_key_legacy(passphrase, &salt)))
            .encrypt(Nonce::from_slice(&nonce), plain.as_ref())
            .map_err(|e| e.to_string())?;
        let mut out = HEADER.to_vec();
        out.extend_from_slice(&salt);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Копия второй версии (ключ ‖ u64 длина базы ‖ база ‖ файлы, SHA‑256).
    fn export_v2(
        db_key: &[u8; 32],
        db_bytes: &[u8],
        files: &[(String, Vec<u8>)],
        passphrase: &str,
    ) -> Result<Vec<u8>, String> {
        use chacha20poly1305::aead::Aead;
        let (mut salt, mut nonce) = ([0u8; 16], [0u8; 12]);
        getrandom::fill(&mut salt).map_err(|e| e.to_string())?;
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let mut plain = db_key.to_vec();
        plain.extend_from_slice(&(db_bytes.len() as u64).to_le_bytes());
        plain.extend_from_slice(db_bytes);
        for (name, bytes) in files {
            plain.extend_from_slice(&(name.len() as u16).to_le_bytes());
            plain.extend_from_slice(name.as_bytes());
            plain.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            plain.extend_from_slice(bytes);
        }
        let ct = ChaCha20Poly1305::new(Key::from_slice(&derive_key_legacy(passphrase, &salt)))
            .encrypt(Nonce::from_slice(&nonce), plain.as_ref())
            .map_err(|e| e.to_string())?;
        let mut out = HEADER2.to_vec();
        out.extend_from_slice(&salt);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }
}
