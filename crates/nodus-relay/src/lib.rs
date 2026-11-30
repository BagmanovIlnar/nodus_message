//! Релей Nodus (ADR‑029): клиенты регистрируются подписанным ключом устройства
//! приветствием с доказательством свежести (`NODUS-RELAY-v1`), затем открывают
//! каналы («пайпы») к другим AID — релей переносит байты каналов как есть.
//! Внутри канала — рукопожатие и MLS самих сторон: релей видит только кто с кем,
//! сколько и когда. Потоки std, как в ядре: по потоку на соединение.
//! ponytail: реестр в памяти, без персистентности и спула — офлайн-доставка
//! (store-and-forward шифротекстов) отдельным заходом; широковещательные
//! Joined/Left всем — при сотнях клиентов сделать подписки по контактам.

use nodus_protocol::RelayFrame;
use nodus_protocol::nodus::protocol::v1::Hello;
use prost::Message;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Aid = [u8; 32];

/// Регистрация должна уложиться в это время.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(15);
/// Нет кадров (в том числе Pong на Ping) — считаем клиента отвалившимся.
const IDLE: Duration = Duration::from_secs(90);
/// Запись одному клиенту не должна держать остальных.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

struct Peer {
    writer: Arc<Mutex<TcpStream>>,
    /// Поколение подключения: старый поток не должен снести регистрацию нового.
    generation: u64,
    pipes: Vec<u64>,
}

#[derive(Default)]
struct Registry {
    peers: HashMap<Aid, Peer>,
    /// Канал → его стороны.
    pipes: HashMap<u64, (Aid, Aid)>,
}

/// Работающий релей: адрес и остановка (закрывает слушатель; живые сессии
/// закрываются сами по таймауту простоя).
pub struct Relay {
    listener: TcpListener,
    reg: Arc<Mutex<Registry>>,
    stop: Arc<AtomicBool>,
}

impl Relay {
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Сколько клиентов и каналов сейчас.
    pub fn stats(&self) -> (usize, usize) {
        let r = self.reg.lock().unwrap();
        (r.peers.len(), r.pipes.len())
    }

    /// Закрыть слушатель и всех клиентов.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let peers: Vec<Arc<Mutex<TcpStream>>> = {
            let r = self.reg.lock().unwrap();
            r.peers.values().map(|p| p.writer.clone()).collect()
        };
        for w in peers {
            let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
        }
    }
}

fn send(writer: &Arc<Mutex<TcpStream>>, frame: &RelayFrame) -> bool {
    let mut wire = Vec::new();
    if nodus_protocol::relay::encode(frame, &mut wire).is_err() {
        return false;
    }
    let Ok(mut w) = writer.lock() else {
        return false;
    };
    w.write_all(&wire).is_ok()
}

fn read(
    stream: &mut TcpStream,
    dec: &mut nodus_protocol::framing::Decoder,
) -> std::io::Result<RelayFrame> {
    let mut buf = [0u8; 16 * 1024];
    loop {
        if let Some(body) = dec.pop() {
            return postcard::from_bytes(&body).map_err(std::io::Error::other);
        }
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "соединение закрыто",
            ));
        }
        dec.feed(&buf[..n]).map_err(std::io::Error::other)?;
    }
}

/// Слушать входящие подключения (поток на каждого). Остановка — [`Relay::stop`].
pub fn serve(listener: TcpListener) -> std::io::Result<Relay> {
    let reg = Arc::new(Mutex::new(Registry::default()));
    let (next_pipe, next_gen) = (Arc::new(AtomicU64::new(1)), Arc::new(AtomicU64::new(1)));
    let stop = Arc::new(AtomicBool::new(false));
    listener.set_nonblocking(true)?;
    std::thread::Builder::new()
        .name("nodus-relay-accept".into())
        .spawn({
            let (reg, next_pipe, next_gen, stop) = (
                reg.clone(),
                next_pipe.clone(),
                next_gen.clone(),
                stop.clone(),
            );
            let listener = listener.try_clone()?;
            move || loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let (reg, np, ng) = (reg.clone(), next_pipe.clone(), next_gen.clone());
                        let _ = std::thread::Builder::new()
                            .name("nodus-relay-session".into())
                            .spawn(move || session(stream, reg, np, ng));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => break,
                }
            }
        })?;
    Ok(Relay {
        listener,
        reg,
        stop,
    })
}

/// Одна сессия: регистрация, затем кадры до обрыва или простоя.
fn session(
    mut stream: TcpStream,
    reg: Arc<Mutex<Registry>>,
    next_pipe: Arc<AtomicU64>,
    next_gen: Arc<AtomicU64>,
) {
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = stream.set_read_timeout(Some(REGISTER_TIMEOUT));
    let mut dec = nodus_protocol::framing::Decoder::new();
    let aid = match register(&mut stream, &mut dec) {
        Ok(aid) => aid,
        Err(e) => {
            eprintln!("nodus-relay: регистрация не принята: {e}");
            return;
        }
    };
    let _ = stream.set_read_timeout(Some(IDLE));
    let writer = match stream.try_clone() {
        Ok(w) => Arc::new(Mutex::new(w)),
        Err(_) => return,
    };
    let generation = next_gen.fetch_add(1, Ordering::Relaxed);
    let online;
    {
        let mut r = reg.lock().unwrap();
        // Повторное подключение того же AID: старое заменяем, его каналы закрываем.
        if let Some(old) = r.peers.remove(&aid) {
            let _ = old
                .writer
                .lock()
                .unwrap()
                .shutdown(std::net::Shutdown::Both);
            close_pipes(&mut r, &aid, &old.pipes);
        }
        online = r.peers.keys().map(|a| a.to_vec()).collect();
        r.peers.insert(
            aid,
            Peer {
                writer: writer.clone(),
                generation,
                pipes: Vec::new(),
            },
        );
    }
    send(&writer, &RelayFrame::Welcome { online });
    broadcast(&reg, &aid, &RelayFrame::Joined(aid.to_vec()));
    loop {
        let frame = match read(&mut stream, &mut dec) {
            Ok(f) => f,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::UnexpectedEof {
                    eprintln!("nodus-relay: {aid:x?}: {e}");
                }
                break;
            }
        };
        let mut reply = Vec::new();
        match frame {
            RelayFrame::Ping => {
                send(&writer, &RelayFrame::Pong);
            }
            RelayFrame::Open { tag, to } => {
                let target: Option<Aid> = to.as_slice().try_into().ok().filter(|t| *t != aid);
                let opened = target.and_then(|t| {
                    let mut r = reg.lock().unwrap();
                    if !r.peers.contains_key(&t) {
                        return None;
                    }
                    let pipe = next_pipe.fetch_add(1, Ordering::Relaxed);
                    r.pipes.insert(pipe, (aid, t));
                    r.peers.get_mut(&t).unwrap().pipes.push(pipe);
                    r.peers.get_mut(&aid).unwrap().pipes.push(pipe);
                    Some((pipe, r.peers[&t].writer.clone()))
                });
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
                    .map(|(a, b)| if a == aid { b } else { a });
                match other {
                    Some(to) => {
                        let w = reg.lock().unwrap().peers.get(&to).map(|p| p.writer.clone());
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
                    .map(|(a, b)| if a == aid { b } else { a });
                if let Some(to) = other
                    && let Some(w) = reg.lock().unwrap().peers.get(&to).map(|p| p.writer.clone())
                {
                    send(&w, &RelayFrame::Close { pipe });
                }
                drop_pipe(&reg, pipe);
            }
            // Ответы релея от клиента — игнорируем.
            _ => {}
        }
        for f in &reply {
            if !send(&writer, f) {
                break;
            }
        }
    }
    // Уход: закрываем каналы с обеих сторон, снимаем регистрацию (если не заменена).
    let replaced = {
        let mut r = reg.lock().unwrap();
        let mine = r
            .peers
            .get(&aid)
            .filter(|p| p.generation == generation)
            .map(|p| p.pipes.clone());
        match mine {
            Some(pipes) => {
                r.peers.remove(&aid);
                close_pipes(&mut r, &aid, &pipes);
                false
            }
            None => true,
        }
    };
    let _ = stream.shutdown(std::net::Shutdown::Both);
    if !replaced {
        broadcast(&reg, &aid, &RelayFrame::Left(aid.to_vec()));
    }
}

/// Регистрация: `Hello` → `Challenge` → `Proof`; возвращает AID.
fn register(
    stream: &mut TcpStream,
    dec: &mut nodus_protocol::framing::Decoder,
) -> Result<Aid, String> {
    let (signed, root) = match read(stream, dec).map_err(|e| e.to_string())? {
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
    let mut nonce = [0u8; 32];
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let mut wire = Vec::new();
    nodus_protocol::relay::encode(&RelayFrame::Challenge { nonce }, &mut wire)?;
    stream.write_all(&wire).map_err(|e| e.to_string())?;
    match read(stream, dec).map_err(|e| e.to_string())? {
        RelayFrame::Proof { signature } => {
            nodus_protocol::verify_relay_proof(&signature, &hello, &nonce, &device_pk)
                .map_err(|e| e.to_string())?;
        }
        f => return Err(format!("ждал Proof, получил {f:?}")),
    }
    Ok(aid)
}

fn broadcast(reg: &Mutex<Registry>, except: &Aid, frame: &RelayFrame) {
    let writers: Vec<Arc<Mutex<TcpStream>>> = {
        let r = reg.lock().unwrap();
        r.peers
            .iter()
            .filter(|(a, _)| *a != except)
            .map(|(_, p)| p.writer.clone())
            .collect()
    };
    for w in writers {
        send(&w, frame);
    }
}

/// Каналы `pipes` стороны `aid` закрыть: другой стороне — `Close`.
fn close_pipes(r: &mut Registry, aid: &Aid, pipes: &[u64]) {
    for pipe in pipes {
        let other = r
            .pipes
            .remove(pipe)
            .map(|(a, b)| if a == *aid { b } else { a });
        if let Some(to) = other
            && let Some(p) = r.peers.get_mut(&to)
        {
            p.pipes.retain(|x| x != pipe);
            send(&p.writer, &RelayFrame::Close { pipe: *pipe });
        }
    }
}

fn drop_pipe(reg: &Mutex<Registry>, pipe: u64) {
    let mut r = reg.lock().unwrap();
    if let Some((a, b)) = r.pipes.remove(&pipe) {
        for aid in [a, b] {
            if let Some(p) = r.peers.get_mut(&aid) {
                p.pipes.retain(|x| *x != pipe);
            }
        }
    }
}
