//! Открывает настоящую базу пользователя (ключ — в ключевнице) и печатает, что в
//! ней есть, ничего не записывая: `cargo run -p nodus-core --example open_default`.
fn main() {
    let path = nodus_core::default_db_path(None).unwrap();
    let db = nodus_core::Storage::open_default().unwrap();
    let conversations = db.conversations().unwrap();
    println!("База: {}", path.display());
    for c in &conversations {
        let n = db.messages(c.id, None, 1000).unwrap().len();
        println!("  «{}»: сообщений — {n}", c.title);
    }
}
