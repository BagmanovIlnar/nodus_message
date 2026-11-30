//! `nodus-relay [--listen=адрес:порт] [--spool-dir=каталог]` — релей Nodus
//! (ADR‑029). Адрес также из `NODUS_RELAY_LISTEN` (по умолчанию `0.0.0.0:7100`),
//! каталог спула — из `NODUS_RELAY_SPOOL` (без него спул только в памяти и
//! теряется при перезапуске).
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
    let listener = match TcpListener::bind(&listen) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("nodus-relay: не удалось слушать {listen}: {e}");
            std::process::exit(1);
        }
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
    let relay =
        nodus_relay::serve_with_spool(listener, spool_dir).expect("не удалось запустить релей");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
        let (peers, pipes, spooled) = relay.stats();
        eprintln!("nodus-relay: клиентов {peers}, каналов {pipes}, в спуле {spooled}");
    }
}
