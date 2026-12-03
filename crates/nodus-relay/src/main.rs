//! `nodus-relay [--listen=адрес:порт] [--spool-dir=каталог] [--no-tls]` — релей
//! Nodus (ADR‑029). Адрес также из `NODUS_RELAY_LISTEN` (по умолчанию
//! `0.0.0.0:7100`), каталог спула — из `NODUS_RELAY_SPOOL` (без него спул только
//! в памяти и теряется при перезапуске). Клиенты говорят TLS (ADR‑031): клиенты
//! подключаются по `tls://адрес:порт` и закрепляют отпечаток сертификата; он
//! печатается при старте и лежит вместе со спулом (`relay.der`/`relay-key.der`),
//! а без каталога — новый при каждом запуске. `--no-tls` — по‑старому, без TLS.
use nodus_protocol::tls::Identity;
use std::net::TcpListener;

fn main() {
    let listen = std::env::args()
        .find_map(|a| a.strip_prefix("--listen=").map(str::to_owned))
        .or_else(|| std::env::var("NODUS_RELAY_LISTEN").ok())
        .unwrap_or_else(|| "0.0.0.0:7100".into());
    let spool_dir = std::env::args()
        .find_map(|a| a.strip_prefix("--spool-dir=").map(str::to_owned))
        .or_else(|| std::env::var("NODUS_RELAY_SPOOL").ok())
        .map(std::path::PathBuf::from);
    let no_tls = std::env::args().any(|a| a == "--no-tls")
        || std::env::var("NODUS_RELAY_TLS").is_ok_and(|v| v == "0");
    let listener = match TcpListener::bind(&listen) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("nodus-relay: не удалось слушать {listen}: {e}");
            std::process::exit(1);
        }
    };
    // Сертификат: из каталога спула, без него — из ~/.nodus-relay; иначе каждый
    // запуск — новый отпечаток и переподтверждение на всех клиентах.
    let files = spool_dir
        .as_ref()
        .cloned()
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|h| std::path::PathBuf::from(h).join(".nodus-relay"))
        })
        .map(|d| (d.join("relay.der"), d.join("relay-key.der")));
    let identity = if no_tls {
        None
    } else {
        let id = match &files {
            Some((c, k)) if c.is_file() && k.is_file() => {
                match (std::fs::read(c), std::fs::read(k)) {
                    (Ok(c), Ok(k)) => Some(Identity::from_bytes(c, k)),
                    _ => None,
                }
            }
            _ => None,
        }
        .unwrap_or_else(|| {
            let id = Identity::generate().expect("сертификат релея");
            if let Some(dir) = files.as_ref().and_then(|(c, _)| c.parent()) {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Some((c, k)) = &files
                && (std::fs::write(c, id.to_bytes().0).is_err()
                    || std::fs::write(k, id.to_bytes().1).is_err())
            {
                eprintln!(
                    "nodus-relay: сертификат не сохранён — отпечаток сменится при перезапуске"
                );
            }
            id
        });
        Some(id)
    };
    println!(
        "nodus-relay: слушаем {} (простой клиента {} с, регистрация {} с)",
        listener
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_default(),
        90,
        15
    );
    if let Some(dir) = &spool_dir {
        println!(
            "nodus-relay: спул на диске {}",
            dir.join("spool.bin").display()
        );
    }
    if let Some((c, _)) = &files {
        println!("nodus-relay: сертификат {}", c.display());
    }
    if let Some(id) = &identity {
        println!(
            "nodus-relay: TLS, отпечаток сертификата: {}",
            nodus_protocol::tls::hex_fp(&id.fingerprint())
        );
    } else {
        println!("nodus-relay: без TLS (--no-tls)");
    }
    let relay = match &identity {
        Some(id) => nodus_relay::serve_tls_with_spool(listener, spool_dir, id),
        None => nodus_relay::serve_with_spool(listener, spool_dir),
    }
    .expect("не удалось запустить релей");
    if let Some(port) = relay.stun_port {
        println!("nodus-relay: STUN (UDP) на порту {port}");
    }
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
        let (peers, pipes, spooled) = relay.stats();
        eprintln!("nodus-relay: клиентов {peers}, каналов {pipes}, в спуле {spooled}");
    }
}
