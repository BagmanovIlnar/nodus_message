//! `nodus-relay [--listen=адрес:порт]` — релей Nodus (ADR‑029). Адрес также из
//! `NODUS_RELAY_LISTEN`; по умолчанию `0.0.0.0:7100`.
use std::net::TcpListener;

fn main() {
    let listen = std::env::args()
        .find_map(|a| a.strip_prefix("--listen=").map(str::to_owned))
        .or_else(|| std::env::var("NODUS_RELAY_LISTEN").ok())
        .unwrap_or_else(|| "0.0.0.0:7100".into());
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
    let relay = nodus_relay::serve(listener).expect("не удалось запустить релей");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
        let (peers, pipes, spooled) = relay.stats();
        eprintln!("nodus-relay: клиентов {peers}, каналов {pipes}, в спуле {spooled}");
    }
}
