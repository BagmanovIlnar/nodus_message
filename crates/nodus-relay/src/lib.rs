//! Релей Nodus (ADR‑029): клиенты регистрируются подписанным ключом устройства
//! приветствием с доказательством свежести (`NODUS-RELAY-v1`), затем открывают
//! каналы («пайпы») к другим AID — релей переносит байты каналов как есть.
//! Внутри канала — рукопожатие и MLS самих сторон: релей видит только кто с кем,
//! сколько и когда. Потоки std, как в ядре: по потоку на соединение. Спул (M4):
//! `Store` держит записи для офлайн‑адресата до его регистрации, `SpoolAck`
//! удаляет, отправителю (если в сети) — `Delivered`. Записи — шифротексты MLS,
//! релею недоступные. TLS (ADR‑031): с сертификатом релей принимает клиентов
//! по `tls://` — клиент закрепляет отпечаток при первом подключении.
//! ponytail: реестр и спул в памяти (перезапуск релея теряет накопленное;
//! персистентность — когда появится второй релей), квоты фиксированные,
//! широковещательные Joined/Left всем — при сотнях клиентов сделать подписки по
//! контактам.

use nodus_protocol::nodus::protocol::v1::Hello;
use nodus_protocol::relay::SpoolItem;
use nodus_protocol::tls::{self, BoxWire};
use nodus_protocol::{RelayFrame, framing};
use prost::Message;
use std::collections::HashMap;
use std::io::Write;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Aid = [u8; 32];

/// Регистрация должна уложиться в это время.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(15);
/// Нет кадров (в том числе Pong на Ping) — считаем клиента отвалившимся.
const IDLE: Duration = Duration::from_secs(90);
/// Запись одному клиенту не должна держать остальных.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Спул: записей и байт на адресата, срок хранения.
const SPOOL_MAX_ITEMS: usize = 200;
const SPOOL_MAX_BYTES: usize = 32 * 1024 * 1024;
const SPOOL_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
/// Одним `Spooled` не больше этого: декодер клиента читает кадры по 16 КиБ.
const SPOOL_CHUNK: usize = 512 * 1024;
/// Одновременно подключённых (включая не прошедших регистрацию) и каналов у
/// одного клиента: релей — общий, исчерпание потоков и памяти недопустимо.
const MAX_SESSIONS: usize = 4096;
const MAX_PIPES: usize = 128;
/// Подключений с одного адреса в минуту: легальный клиент переподключается не
/// чаще раза в 5 с, а флуд `Hello` (проверка подписи — CPU) с одного адреса обрезается.
const REG_PER_MIN: u32 = 60;

/// Счётчик подключений по адресам: окно минута, лишнее — закрыть сразу.
#[derive(Default)]
struct Limiter(Arc<Mutex<HashMap<IpAddr, (Instant, u32)>>>);

impl Limiter {
    fn allow(&self, ip: IpAddr) -> bool {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 4096 {
            map.retain(|_, (t, _)| t.elapsed() < Duration::from_secs(60));
        }
        let now = Instant::now();
        let e = map.entry(ip).or_insert((now, 0));
        if e.0.elapsed() >= Duration::from_secs(60) {
            *e = (now, 0);
        }
        e.1 += 1;
        e.1 <= REG_PER_MIN
    }
}

struct Peer {
    /// Очередь кадров этому клиенту; пишет поток его же сессии (TLS так умеет),
    /// `wake` будит его сразу.
    out: Out,
    /// Клон сокета — закрыть сессию снаружи.
    control: TcpStream,
    /// Поколение подключения: старый поток не должен снести регистрацию нового.
    generation: u64,
    pipes: Vec<u64>,
}

/// Запись спула с временем помещения.
struct Spooled {
    id: u64,
    from: Aid,
    message: u64,
    bytes: Vec<u8>,
    at: std::time::Instant,
}

/// Сессия у релея — одно устройство аккаунта: AID + ключ устройства.
type Sess = (Aid, [u8; 32]);

#[derive(Default)]
struct Registry {
    peers: HashMap<Sess, Peer>,
    /// Канал → его стороны (сессии).
    pipes: HashMap<u64, (Sess, Sess)>,
    /// Спул: адресат → накопленное.
    spool: HashMap<Aid, Vec<Spooled>>,
    next_item: u64,
    /// Журнал спула на диске (`--spool-dir`): записи переживают перезапуск релея.
    log: Option<SpoolLog>,
}

/// Запись спула на диске: `u32 LE длина ‖ postcard`.
#[derive(serde::Serialize, serde::Deserialize)]
struct SpoolRecord {
    id: u64,
    from: Aid,
    to: Aid,
    message: u64,
    bytes: Vec<u8>,
    /// Unix ms.
    at: u64,
}

#[derive(Clone)]
struct SpoolLog {
    path: std::path::PathBuf,
}

impl SpoolLog {
    /// Прочитать журнал (битый хвост отбрасывается) и поставить записи в спул.
    fn load(path: std::path::PathBuf, r: &mut Registry) {
        let Ok(mut bytes) = std::fs::read(&path) else {
            return;
        };
        let now_ms = unix_ms();
        let mut n = 0;
        while bytes.len() >= 4 {
            let len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
            if len == 0 || bytes.len() < 4 + len {
                break;
            }
            let Ok(rec) = postcard::from_bytes::<SpoolRecord>(&bytes[4..4 + len]) else {
                break;
            };
            bytes.drain(..4 + len);
            let age = Duration::from_millis(now_ms.saturating_sub(rec.at));
            if age >= SPOOL_TTL {
                continue;
            }
            r.next_item = r.next_item.max(rec.id + 1);
            r.spool.entry(rec.to).or_default().push(Spooled {
                id: rec.id,
                from: rec.from,
                message: rec.message,
                bytes: rec.bytes,
                at: std::time::Instant::now() - age,
            });
            n += 1;
        }
        if n > 0 {
            eprintln!("nodus-relay: из журнала восстановлено записей спула: {n}");
            SpoolLog { path }.rewrite(&r.spool);
        }
    }

    /// Дописать запись.
    fn append(&self, to: &Aid, s: &Spooled) {
        let rec = SpoolRecord {
            id: s.id,
            from: s.from,
            to: *to,
            message: s.message,
            bytes: s.bytes.clone(),
            at: unix_ms().saturating_sub(s.at.elapsed().as_millis() as u64),
        };
        let Ok(mut body) = postcard::to_stdvec(&rec) else {
            return;
        };
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            && let Ok(len) = u32::try_from(body.len())
        {
            body.insert(0, len as u8);
            body.insert(1, (len >> 8) as u8);
            body.insert(2, (len >> 16) as u8);
            body.insert(3, (len >> 24) as u8);
            let _ = f.write_all(&body);
        }
    }

    /// Переписать целиком (после раздачи или отбраковки протухших).
    fn rewrite(&self, spool: &HashMap<Aid, Vec<Spooled>>) {
        let mut out = Vec::new();
        for (to, list) in spool {
            for s in list {
                let rec = SpoolRecord {
                    id: s.id,
                    from: s.from,
                    message: s.message,
                    bytes: s.bytes.clone(),
                    to: *to,
                    at: unix_ms().saturating_sub(s.at.elapsed().as_millis() as u64),
                };
                let Ok(body) = postcard::to_stdvec(&rec) else {
                    continue;
                };
                out.extend_from_slice(&(body.len() as u32).to_le_bytes());
                out.extend_from_slice(&body);
            }
        }
        let tmp = self.path.with_extension("tmp");
        if std::fs::write(&tmp, &out).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Registry {
    /// Спул адресата одним кадром (без протухших), не больше `SPOOL_CHUNK` байт.
    fn spool_items(&mut self, aid: &Aid) -> Vec<SpoolItem> {
        let Some(list) = self.spool.get_mut(aid) else {
            return Vec::new();
        };
        list.retain(|s| s.at.elapsed() < SPOOL_TTL);
        let mut total = 0;
        let n = list
            .iter()
            .take_while(|s| {
                let fits = total + s.bytes.len() <= SPOOL_CHUNK;
                if fits {
                    total += s.bytes.len();
                }
                fits
            })
            .count();
        list.iter()
            .take(n)
            .map(|s| SpoolItem {
                id: s.id,
                from: s.from.to_vec(),
                message: s.message,
                bytes: s.bytes.clone(),
            })
            .collect()
    }
}

/// Устройства аккаунта в сети (в порядке подключения).
fn sessions(r: &Registry, aid: &Aid) -> Vec<Sess> {
    r.peers.keys().filter(|(a, _)| a == aid).copied().collect()
}

/// Самое ранее подключенное устройство аккаунта — спул и «любое устройство» идут ему.
fn first(r: &Registry, aid: &Aid) -> Option<Sess> {
    sessions(r, aid)
        .into_iter()
        .min_by_key(|s| r.peers.get(s).map_or(u64::MAX, |p| p.generation))
}

/// Отдать адресату его спул, если он в сети и спул не пуст.
fn push_spool(reg: &Mutex<Registry>, aid: &Aid) {
    let (writer, items) = {
        let mut r = reg.lock().unwrap();
        let Some(writer) = first(&r, aid).and_then(|s| r.peers.get(&s).map(|p| p.out.clone()))
        else {
            return;
        };
        (writer, r.spool_items(aid))
    };
    if !items.is_empty() {
        send(&writer, &RelayFrame::Spooled { items });
    }
}

/// Работающий релей: адрес и остановка (закрывает слушатель; живые сессии
/// закрываются сами по таймауту простоя).
pub struct Relay {
    listener: TcpListener,
    reg: Arc<Mutex<Registry>>,
    stop: Arc<AtomicBool>,
    /// Порт STUN по UDP (тот же, что TCP); `None` — не запущен.
    pub stun_port: Option<u16>,
}

impl Relay {
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Сколько клиентов, каналов и записей спула сейчас.
    pub fn stats(&self) -> (usize, usize, usize) {
        let r = self.reg.lock().unwrap();
        (
            r.peers.len(),
            r.pipes.len(),
            r.spool.values().map(Vec::len).sum(),
        )
    }

    /// Закрыть слушатель и всех клиентов.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let peers: Vec<std::io::Result<TcpStream>> = {
            let r = self.reg.lock().unwrap();
            r.peers.values().map(|p| p.control.try_clone()).collect()
        };
        for w in peers.into_iter().flatten() {
            let _ = w.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Очередь кадров клиенту с будильником его потока.
#[derive(Clone)]
struct Out {
    tx: Sender<RelayFrame>,
    wake: tls::Wake,
}

impl Out {
    /// Кадр в очередь; очередь мертва — клиент уже ушёл.
    fn send(&self, frame: &RelayFrame) -> bool {
        if self.tx.send(frame.clone()).is_err() {
            return false;
        }
        self.wake.knock();
        true
    }
}

fn send(out: &Out, frame: &RelayFrame) -> bool {
    out.send(frame)
}

/// Кадр из очереди в байты (ничего — `None`).
fn next_wire(rx: &Receiver<RelayFrame>) -> Option<Vec<u8>> {
    let frame = rx.try_recv().ok()?;
    let mut wire = Vec::new();
    nodus_protocol::relay::encode(&frame, &mut wire).ok()?;
    Some(wire)
}

fn read(
    stream: &mut dyn nodus_protocol::tls::Wire,
    dec: &mut framing::Decoder,
    wake: (&TcpStream, &tls::Wake),
) -> std::io::Result<RelayFrame> {
    tls::read_with(
        stream,
        dec,
        |b| postcard::from_bytes(b).map_err(std::io::Error::other),
        || None,
        Some(wake),
    )
}

/// Слушать входящие подключения (поток на каждого). Остановка — [`Relay::stop`].
pub fn serve(listener: TcpListener) -> std::io::Result<Relay> {
    serve_with_spool(listener, None)
}

/// Как [`serve`], но спул лежит в каталоге `dir` и переживает перезапуск релея.
pub fn serve_with_spool(
    listener: TcpListener,
    dir: Option<std::path::PathBuf>,
) -> std::io::Result<Relay> {
    serve_impl(listener, dir, None)
}

/// Как [`serve_with_spool`], но клиенты говорят TLS (сертификат `identity`).
pub fn serve_tls_with_spool(
    listener: TcpListener,
    dir: Option<std::path::PathBuf>,
    identity: &tls::Identity,
) -> std::io::Result<Relay> {
    let cfg = tls::server_config(identity).map_err(std::io::Error::other)?;
    serve_impl(listener, dir, Some(cfg))
}

fn serve_impl(
    listener: TcpListener,
    dir: Option<std::path::PathBuf>,
    tls: Option<tls::ServerTls>,
) -> std::io::Result<Relay> {
    let mut registry = Registry::default();
    if let Some(dir) = dir {
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("spool.bin");
        SpoolLog::load(path.clone(), &mut registry);
        registry.log = Some(SpoolLog { path });
    }
    let reg = Arc::new(Mutex::new(registry));
    let (next_pipe, next_gen) = (Arc::new(AtomicU64::new(1)), Arc::new(AtomicU64::new(1)));
    let live = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let limiter = Limiter::default();
    // STUN на том же порту по UDP: внешний адрес клиента для звонков (ADR‑031).
    let stun_port = stun_server(&listener, stop.clone());
    listener.set_nonblocking(true)?;
    std::thread::Builder::new()
        .name("nodus-relay-accept".into())
        .spawn({
            let (reg, next_pipe, next_gen, stop, live) = (
                reg.clone(),
                next_pipe.clone(),
                next_gen.clone(),
                stop.clone(),
                live.clone(),
            );
            let limiter = Limiter(limiter.0.clone());
            let listener = listener.try_clone()?;
            move || {
                // Подряд неудачных accept: исчерпание дескрипторов и т. п. — не
                // повод умирать; слушатель мёртв, только если не оживает 20 с.
                let mut failures = 0u32;
                loop {
                    match listener.accept() {
                        Ok((stream, peer)) => {
                            failures = 0;
                            if !limiter.allow(peer.ip()) {
                                continue; // флуд с этого адреса — закрываем не читая
                            }
                            if live.load(Ordering::Relaxed) >= MAX_SESSIONS {
                                eprintln!("nodus-relay: слишком много подключений — отказ");
                                continue;
                            }
                            let _ = stream.set_nonblocking(false);
                            let (reg, np, ng) = (reg.clone(), next_pipe.clone(), next_gen.clone());
                            let tls = tls.clone();
                            let live = live.clone();
                            let _ = std::thread::Builder::new()
                                .name("nodus-relay-session".into())
                                .spawn(move || {
                                    live.fetch_add(1, Ordering::Relaxed);
                                    let control = match stream.try_clone() {
                                        Ok(c) => c,
                                        Err(_) => return,
                                    };
                                    let stream: BoxWire = match &tls {
                                        Some(cfg) => match tls::server(stream, cfg) {
                                            Ok(s) => s,
                                            Err(_) => return,
                                        },
                                        None => Box::new(stream),
                                    };
                                    session(stream, control, reg, np, ng);
                                    live.fetch_sub(1, Ordering::Relaxed);
                                });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if stop.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Err(e) => {
                            failures += 1;
                            if failures >= 100 {
                                eprintln!("nodus-relay: слушатель не оживает: {e}");
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    }
                }
            }
        })?;
    Ok(Relay {
        listener,
        reg,
        stop,
        stun_port,
    })
}

/// UDP‑слушатель STUN на порту релея; `None`, если порт по UDP не занялся.
fn stun_server(listener: &TcpListener, stop: Arc<AtomicBool>) -> Option<u16> {
    let addr = listener.local_addr().ok()?;
    let udp = match std::net::UdpSocket::bind(addr) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("nodus-relay: STUN по UDP не запущен ({e}) — звонки без обхода NAT");
            return None;
        }
    };
    let port = udp.local_addr().ok()?.port();
    udp.set_read_timeout(Some(Duration::from_millis(500)))
        .ok()?;
    std::thread::Builder::new()
        .name("nodus-relay-stun".into())
        .spawn(move || {
            let mut buf = [0u8; 548];
            while !stop.load(Ordering::Relaxed) {
                match udp.recv_from(&mut buf) {
                    Ok((n, peer)) => {
                        if nodus_protocol::stun::is_binding_request(&buf[..n])
                            && let Some(resp) =
                                Some(nodus_protocol::stun::binding_response(&buf[..n], peer))
                            && !resp.is_empty()
                            && udp.send_to(&resp, peer).is_err()
                        {
                            break;
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => break,
                }
            }
        })
        .ok()?;
    Some(port)
}

/// Одна сессия: регистрация, затем кадры до обрыва или простоя. Поток сессии
/// единственный владеет потоком: ждёт сокет и будильник (`Wake`) и пишет очередь
/// (`Peer::out`) сразу, поэтому TLS работает без общих блокировок.
fn session(
    mut stream: BoxWire,
    control: TcpStream,
    reg: Arc<Mutex<Registry>>,
    next_pipe: Arc<AtomicU64>,
    next_gen: Arc<AtomicU64>,
) {
    let _ = control.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = control.set_read_timeout(Some(REGISTER_TIMEOUT));
    let wake = tls::Wake::pair().expect("труба‑будильник релея");
    let mut dec = framing::Decoder::new();
    let (aid, device) = match register(&mut stream, &mut dec, (&control, &wake)) {
        Ok(sess) => sess,
        Err(e) => {
            eprintln!("nodus-relay: регистрация не принята: {e}");
            return;
        }
    };
    let sess: Sess = (aid, device);
    let _ = control.set_read_timeout(Some(tls::POLL));
    let (tx, queue) = std::sync::mpsc::channel::<RelayFrame>();
    let out = Out { tx, wake };
    let generation = next_gen.fetch_add(1, Ordering::Relaxed);
    let online;
    {
        let mut r = reg.lock().unwrap();
        // Повторное подключение того же устройства: старое заменяем, его каналы закрываем.
        // Другое устройство того же AID живёт рядом.
        if let Some(old) = r.peers.remove(&sess) {
            let _ = old.control.shutdown(std::net::Shutdown::Both);
            close_pipes(&mut r, &sess, &old.pipes);
        }
        online = r
            .peers
            .keys()
            .map(|(a, _)| *a)
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .map(|a| a.to_vec())
            .collect();
        r.peers.insert(
            sess,
            Peer {
                out: out.clone(),
                control: control.try_clone().expect("клон сокета сессии"),
                generation,
                pipes: Vec::new(),
            },
        );
    }
    send(&out, &RelayFrame::Welcome { online });
    broadcast(
        &reg,
        &sess,
        &RelayFrame::Joined {
            aid: aid.to_vec(),
            device: device.to_vec(),
        },
    );
    push_spool(&reg, &aid);
    let mut last = std::time::Instant::now();
    loop {
        // Простой длиннее IDLE — закрыть свой сокет, чтение вернёт EOF.
        if last.elapsed() > IDLE {
            break;
        }
        let frame = match tls::read_with(
            stream.as_mut(),
            &mut dec,
            |b| postcard::from_bytes(b).map_err(std::io::Error::other),
            || {
                if last.elapsed() > IDLE {
                    let _ = control.shutdown(std::net::Shutdown::Both);
                }
                next_wire(&queue)
            },
            Some((&control, &out.wake)),
        ) {
            Ok(f) => f,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::UnexpectedEof {
                    eprintln!("nodus-relay: {aid:x?}: {e}");
                }
                break;
            }
        };
        last = std::time::Instant::now();
        let mut reply = Vec::new();
        match frame {
            RelayFrame::Ping => {
                send(&out, &RelayFrame::Pong);
            }
            RelayFrame::Open { tag, to, device } => {
                // К своему аккаунту — канал к своему другому устройству (ADR‑032).
                let target: Option<Sess> = to
                    .as_slice()
                    .try_into()
                    .ok()
                    .and_then(|t| {
                        let r = reg.lock().unwrap();
                        match device.as_deref().map(|d| d.try_into()) {
                            // Конкретное устройство: должно быть в сети.
                            Some(Ok(d)) => r.peers.contains_key(&(t, d)).then_some((t, d)),
                            // Любое устройство аккаунта — первое (старейшее), кроме себя.
                            _ => sessions(&r, &t)
                                .into_iter()
                                .filter(|s| *s != sess)
                                .min_by_key(|s| r.peers.get(s).map_or(u64::MAX, |p| p.generation)),
                        }
                    })
                    .filter(|t| *t != sess);
                // Квота каналов — на каждого из сторон: клиент, открывающий
                // каналы без меры, не должен съесть реестр.
                let capped = target.is_some_and(|t| {
                    let r = reg.lock().unwrap();
                    r.peers
                        .get(&sess)
                        .is_some_and(|p| p.pipes.len() >= MAX_PIPES)
                        || r.peers.get(&t).is_some_and(|p| p.pipes.len() >= MAX_PIPES)
                });
                let opened = if capped {
                    None
                } else {
                    target.map(|t| {
                        let mut r = reg.lock().unwrap();
                        let pipe = next_pipe.fetch_add(1, Ordering::Relaxed);
                        r.pipes.insert(pipe, (sess, t));
                        r.peers.get_mut(&t).unwrap().pipes.push(pipe);
                        r.peers.get_mut(&sess).unwrap().pipes.push(pipe);
                        (pipe, r.peers[&t].out.clone())
                    })
                };
                match opened {
                    Some((pipe, other)) => {
                        send(
                            &other,
                            &RelayFrame::Incoming {
                                pipe,
                                from: aid.to_vec(),
                            },
                        );
                        reply.push(RelayFrame::Opened { tag, pipe });
                    }
                    None => reply.push(RelayFrame::Offline { tag }),
                }
            }
            RelayFrame::Data { pipe, bytes } => {
                if bytes.len() > nodus_protocol::RELAY_CHUNK {
                    break;
                }
                let other = reg
                    .lock()
                    .unwrap()
                    .pipes
                    .get(&pipe)
                    .copied()
                    .map(|(a, b)| if a == sess { b } else { a });
                match other {
                    Some(to) => {
                        let w = reg.lock().unwrap().peers.get(&to).map(|p| p.out.clone());
                        match w {
                            Some(w) if send(&w, &RelayFrame::Data { pipe, bytes }) => {}
                            _ => {
                                drop_pipe(&reg, pipe);
                                reply.push(RelayFrame::Close { pipe });
                            }
                        }
                    }
                    None => reply.push(RelayFrame::Close { pipe }),
                }
            }
            RelayFrame::Close { pipe } => {
                let other = reg
                    .lock()
                    .unwrap()
                    .pipes
                    .get(&pipe)
                    .copied()
                    .map(|(a, b)| if a == sess { b } else { a });
                if let Some(to) = other
                    && let Some(w) = reg.lock().unwrap().peers.get(&to).map(|p| p.out.clone())
                {
                    send(&w, &RelayFrame::Close { pipe });
                }
                drop_pipe(&reg, pipe);
            }
            RelayFrame::Store { to, message, bytes } => {
                let target: Option<Aid> = to.as_slice().try_into().ok().filter(|t| *t != aid);
                let accepted = match target {
                    Some(t) if bytes.len() <= nodus_protocol::RELAY_CHUNK => {
                        let mut r = reg.lock().unwrap();
                        let next_item = r.next_item;
                        let log = r.log.clone();
                        let list = r.spool.entry(t).or_default();
                        list.retain(|s| s.at.elapsed() < SPOOL_TTL);
                        let bytes_total: usize = list.iter().map(|s| s.bytes.len()).sum();
                        let decision = if list.iter().any(|s| s.message == message && s.from == aid)
                        {
                            true // повтор `Store` после обрыва — не дублируем
                        } else if list.len() < SPOOL_MAX_ITEMS
                            && bytes_total + bytes.len() <= SPOOL_MAX_BYTES
                        {
                            list.push(Spooled {
                                id: next_item,
                                from: aid,
                                message,
                                bytes,
                                at: std::time::Instant::now(),
                            });
                            if let Some(log) = &log {
                                log.append(&t, list.last().expect("только что добавили"));
                            }
                            true
                        } else {
                            false
                        };
                        r.next_item = next_item + 1;
                        decision
                    }
                    _ => false,
                };
                if accepted {
                    // Адресат в сети — отдаём сразу, не дожидаясь его регистрации.
                    push_spool(&reg, &target.expect("принято — адресат есть"));
                    reply.push(RelayFrame::Stored { message });
                } else {
                    reply.push(RelayFrame::Rejected { message });
                }
            }
            RelayFrame::SpoolAck { ids } => {
                let mut delivered: HashMap<Aid, Vec<u64>> = HashMap::new();
                let writers: Vec<(Out, Vec<u64>)> = {
                    let mut r = reg.lock().unwrap();
                    if let Some(list) = r.spool.get_mut(&aid) {
                        list.retain(|s| {
                            if ids.contains(&s.id) {
                                delivered.entry(s.from).or_default().push(s.message);
                                false
                            } else {
                                true
                            }
                        });
                        let log = r.log.clone();
                        if let Some(log) = &log {
                            log.rewrite(&r.spool);
                        }
                    }
                    delivered
                        .into_iter()
                        .filter_map(|(from, messages)| {
                            first(&r, &from)
                                .and_then(|s| r.peers.get(&s))
                                .map(|p| (p.out.clone(), messages))
                        })
                        .collect()
                };
                for (w, messages) in writers {
                    send(
                        &w,
                        &RelayFrame::Delivered {
                            to: aid.to_vec(),
                            messages,
                        },
                    );
                }
            }
            // Ответы релея от клиента — игнорируем.
            _ => {}
        }
        for f in &reply {
            if !send(&out, f) {
                break;
            }
        }
    }
    // Уход: закрываем каналы с обеих сторон, снимаем регистрацию (если не заменена).
    let replaced = {
        let mut r = reg.lock().unwrap();
        let mine = r
            .peers
            .get(&sess)
            .filter(|p| p.generation == generation)
            .map(|p| p.pipes.clone());
        match mine {
            Some(pipes) => {
                r.peers.remove(&sess);
                close_pipes(&mut r, &sess, &pipes);
                false
            }
            None => true,
        }
    };
    let _ = control.shutdown(std::net::Shutdown::Both);
    // «Ушёл» — только когда у аккаунта не осталось устройств.
    if !replaced && sessions(&reg.lock().unwrap(), &aid).is_empty() {
        broadcast(&reg, &sess, &RelayFrame::Left(aid.to_vec()));
    }
}

/// Регистрация: `Hello` → `Challenge` → `Proof`; возвращает AID.
fn register(
    stream: &mut dyn nodus_protocol::tls::Wire,
    dec: &mut framing::Decoder,
    wake: (&TcpStream, &tls::Wake),
) -> Result<Sess, String> {
    let (signed, root) = match read(stream, dec, wake).map_err(|e| e.to_string())? {
        RelayFrame::Hello { signed, root } => (signed, root),
        f => return Err(format!("ждал Hello, получил {f:?}")),
    };
    let root: [u8; 32] = root
        .as_slice()
        .try_into()
        .map_err(|_| "корневой ключ не 32 байта".to_string())?;
    let hello =
        Hello::decode(signed.as_slice()).map_err(|e| format!("Hello не разбирается: {e}"))?;
    let (aid, device_pk) =
        nodus_protocol::verify_relay_hello(&hello, &root).map_err(|e| format!("{e}"))?;
    let device_pk: [u8; 32] = device_pk
        .as_slice()
        .try_into()
        .map_err(|_| "ключ устройства не 32 байта".to_string())?;
    let mut nonce = [0u8; 32];
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let mut wire = Vec::new();
    nodus_protocol::relay::encode(&RelayFrame::Challenge { nonce }, &mut wire)?;
    stream.write_all(&wire).map_err(|e| e.to_string())?;
    match read(stream, dec, wake).map_err(|e| e.to_string())? {
        RelayFrame::Proof { signature } => {
            nodus_protocol::verify_relay_proof(&signature, &hello, &nonce, &device_pk)
                .map_err(|e| e.to_string())?;
        }
        f => return Err(format!("ждал Proof, получил {f:?}")),
    }
    Ok((aid, device_pk))
}

/// Кадр всем сессиям, кроме `except` (другие устройства того же аккаунта — тоже:
/// они должны знать о своих).
fn broadcast(reg: &Mutex<Registry>, except: &Sess, frame: &RelayFrame) {
    let writers: Vec<Out> = {
        let r = reg.lock().unwrap();
        r.peers
            .iter()
            .filter(|(s, _)| *s != except)
            .map(|(_, p)| p.out.clone())
            .collect()
    };
    for w in writers {
        w.send(frame);
    }
}

/// Каналы `pipes` стороны `me` закрыть: другой стороне — `Close`.
fn close_pipes(r: &mut Registry, me: &Sess, pipes: &[u64]) {
    for pipe in pipes {
        let other = r
            .pipes
            .remove(pipe)
            .map(|(a, b)| if a == *me { b } else { a });
        if let Some(to) = other
            && let Some(p) = r.peers.get_mut(&to)
        {
            p.pipes.retain(|x| x != pipe);
            send(&p.out, &RelayFrame::Close { pipe: *pipe });
        }
    }
}

fn drop_pipe(reg: &Mutex<Registry>, pipe: u64) {
    let mut r = reg.lock().unwrap();
    if let Some((a, b)) = r.pipes.remove(&pipe) {
        for s in [a, b] {
            if let Some(p) = r.peers.get_mut(&s) {
                p.pipes.retain(|x| *x != pipe);
            }
        }
    }
}
