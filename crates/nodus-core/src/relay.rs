//! Клиент релея (ADR‑029): одно соединение к релею, по нему — каналы к другим
//! AID. Канал для движка — такой же [`Stream`], как TCP-сокет: по нему идёт
//! обычное рукопожатие ADR‑028 и MLS, релей видит только байты. Адрес с `tls://`
//! — TLS с закреплением отпечатка сертификата (ADR‑031, [`nodus_protocol::tls`]).
//! Один поток: ждёт сокет и будильник (`Wake`), читает кадры релея и попутно
//! пишет кадры движка (+ Ping по простою) — TLS обслуживается одним потоком.
//! Подпись вызова релея делает движок — ключ устройства из его потока не выходит.

use crate::engine::Input;
use crate::net::Stream;
use nodus_protocol::tls::{self, BoxWire};
use nodus_protocol::{RelayFrame, framing};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Ping по простою: релей закрывает клиента без кадров на 90 с.
const PING_EVERY: Duration = Duration::from_secs(30);
/// Нет даже Pong — соединение умерло.
const IDLE: Duration = Duration::from_secs(100);

/// Каналы, для которых уйдёт `Open`, но ещё не пришёл `Opened`: `tag → приёмник байтов`.
pub(crate) type PendingSinks = Arc<Mutex<HashMap<u64, Sender<Vec<u8>>>>>;

/// Живое соединение с релеем (для движка).
pub(crate) struct Link {
    /// Кадры к релею.
    pub(crate) out: Out,
    pub(crate) pending: PendingSinks,
    /// Клон сокета: `shutdown` рвёт соединение, когда релей меняют или выключают.
    pub(crate) control: TcpStream,
    /// Отпечаток сертификата TLS‑релея (`None` — без TLS).
    pub(crate) fingerprint: Option<[u8; 32]>,
}

impl Link {
    /// В спул релея: `to` заберёт, когда появится (ADR‑029, M4).
    pub(crate) fn store(&self, to: &[u8], message: i64, bytes: Vec<u8>) -> Result<(), ()> {
        self.out
            .send(&RelayFrame::Store {
                to: to.to_vec(),
                message: message.max(0) as u64,
                bytes,
            })
            .then_some(())
            .ok_or(())
    }

    /// Записи спула получены и обработаны — можно удалить.
    pub(crate) fn spool_ack(&self, ids: Vec<u64>) {
        self.out.send(&RelayFrame::SpoolAck { ids });
    }
}

/// Очередь кадров к релею с будильником потока ввода‑вывода.
#[derive(Clone)]
pub(crate) struct Out {
    tx: Sender<RelayFrame>,
    wake: tls::Wake,
}

impl Out {
    /// Кадр в очередь (поток релея ушёл — `false`).
    pub(crate) fn send(&self, frame: &RelayFrame) -> bool {
        if self.tx.send(frame.clone()).is_err() {
            return false;
        }
        self.wake.knock();
        true
    }
}

/// `tls://адрес:порт` → (`host:порт`, TLS); иначе — как есть, без TLS.
pub(crate) fn split_tls(address: &str) -> (String, bool) {
    match address.strip_prefix("tls://") {
        Some(rest) => (rest.to_owned(), true),
        None => (address.to_owned(), false),
    }
}

/// Подключиться к релею; результат — событием (`RelayUp` / `RelayDown`).
/// `pin` — закреплённый отпечаток сертификата (для `tls://`).
pub(crate) fn connect(
    address: String,
    generation: u64,
    pin: Option<[u8; 32]>,
    tx: mpsc::Sender<Input>,
) {
    std::thread::Builder::new()
        .name("nodus-relay-dial".into())
        .spawn(move || {
            let (hostport, use_tls) = split_tls(&address);
            let host = hostport
                .rsplit_once(':')
                .map_or(hostport.as_str(), |(h, _)| h);
            let r = crate::engine::dial(&hostport).and_then(|tcp| {
                let _ = tcp.set_nodelay(true);
                let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
                let control = tcp.try_clone()?;
                if !use_tls {
                    return Ok((Box::new(tcp) as BoxWire, control, None));
                }
                let (wire, fp) = tls::client(tcp, host, pin)?;
                Ok((wire, control, Some(fp)))
            });
            match r {
                Ok((stream, control, fingerprint)) => {
                    let link = start(stream, control, fingerprint, generation, tx.clone());
                    let _ = tx.send(Input::RelayUp { generation, link });
                }
                Err(e) => {
                    let _ = tx.send(Input::RelayDown {
                        generation,
                        reason: Some(crate::engine::human_io(&e)),
                    });
                }
            }
        })
        .expect("не удалось запустить поток подключения к релею");
}

fn encode(frame: &RelayFrame, out: &mut Vec<u8>) -> io::Result<()> {
    nodus_protocol::relay::encode(frame, out).map_err(io::Error::other)
}

/// Поток соединения; `Link` — движку.
fn start(
    stream: BoxWire,
    control: TcpStream,
    fingerprint: Option<[u8; 32]>,
    generation: u64,
    tx: mpsc::Sender<Input>,
) -> Link {
    let pending: PendingSinks = Default::default();
    let (out_tx, rx) = mpsc::channel::<RelayFrame>();
    let wake = tls::Wake::pair().expect("труба‑будильник релея");
    let out = Out { tx: out_tx, wake };
    let _ = control.set_read_timeout(Some(tls::POLL));
    let shutdown = control.try_clone().expect("клон сокета релея");
    std::thread::Builder::new()
        .name("nodus-relay-io".into())
        .spawn({
            let (pending, out) = (pending.clone(), out.clone());
            move || reader(stream, shutdown, generation, tx, pending, out, rx)
        })
        .expect("не удалось запустить поток релея");
    Link {
        out,
        pending,
        control,
        fingerprint,
    }
}

fn reader(
    mut stream: BoxWire,
    control: TcpStream,
    generation: u64,
    tx: mpsc::Sender<Input>,
    pending: PendingSinks,
    out: Out,
    queue: Receiver<RelayFrame>,
) {
    let mut dec = framing::Decoder::new();
    let mut sinks: HashMap<u64, Sender<Vec<u8>>> = HashMap::new();
    let send = |i: Input| tx.send(i).is_err();
    // Ping по простою, Pong ждём не дольше IDLE — иначе соединение умерло.
    let mut ping_at = Instant::now() + PING_EVERY;
    let mut pong_by = Instant::now() + IDLE;
    loop {
        let frame = match tls::read_with(
            stream.as_mut(),
            &mut dec,
            |b| postcard::from_bytes(b).map_err(io::Error::other),
            || {
                if Instant::now() > pong_by {
                    let _ = control.shutdown(std::net::Shutdown::Both);
                }
                let mut wire = Vec::new();
                match queue.try_recv() {
                    Ok(f) => encode(&f, &mut wire).ok().map(|_| wire),
                    Err(mpsc::TryRecvError::Empty) => {
                        if Instant::now() >= ping_at {
                            ping_at = Instant::now() + PING_EVERY;
                            encode(&RelayFrame::Ping, &mut wire).ok().map(|_| wire)
                        } else {
                            None
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        let _ = control.shutdown(std::net::Shutdown::Both);
                        None
                    }
                }
            },
            Some((&control, &out.wake)),
        ) {
            Ok(f) => f,
            Err(e) => {
                crate::engine::trace(format!("релей: соединение закрыто: {e}"));
                send(Input::RelayDown {
                    generation,
                    reason: Some(crate::engine::human_io(&e)),
                });
                return;
            }
        };
        match frame {
            RelayFrame::Challenge { nonce } => {
                if send(Input::RelayChallenge { generation, nonce }) {
                    return;
                }
            }
            RelayFrame::Welcome { online } => {
                if send(Input::RelayReady { generation, online }) {
                    return;
                }
            }
            RelayFrame::Joined { aid, device } => {
                if send(Input::RelayJoined {
                    generation,
                    aid,
                    device,
                }) {
                    return;
                }
            }
            RelayFrame::Left(aid) => {
                if send(Input::RelayLeft { generation, aid }) {
                    return;
                }
            }
            RelayFrame::Opened { tag, pipe } => {
                if let Some(sink) = pending.lock().unwrap().remove(&tag) {
                    sinks.insert(pipe, sink);
                }
                if send(Input::RelayOpened {
                    generation,
                    tag,
                    pipe,
                }) {
                    return;
                }
            }
            RelayFrame::Offline { tag } => {
                pending.lock().unwrap().remove(&tag);
                if send(Input::RelayOffline { generation, tag }) {
                    return;
                }
            }
            RelayFrame::Incoming { pipe, from } => {
                let (sink, rx) = mpsc::channel();
                sinks.insert(pipe, sink);
                if send(Input::RelayIncoming {
                    generation,
                    pipe,
                    from,
                    rx,
                }) {
                    return;
                }
            }
            RelayFrame::Data { pipe, bytes } => match sinks.get(&pipe) {
                Some(sink) => {
                    if sink.send(bytes).is_err() {
                        sinks.remove(&pipe);
                    }
                }
                None => {
                    out.send(&RelayFrame::Close { pipe });
                }
            },
            RelayFrame::Close { pipe } => {
                sinks.remove(&pipe); // приёмник канала упал — читатель соединения увидит EOF
            }
            RelayFrame::Stored { message } => {
                if send(Input::RelayStored {
                    generation,
                    message,
                }) {
                    return;
                }
            }
            RelayFrame::Rejected { message } => {
                if send(Input::RelayRejected {
                    generation,
                    message,
                }) {
                    return;
                }
            }
            RelayFrame::Spooled { items } => {
                if send(Input::RelaySpooled { generation, items }) {
                    return;
                }
            }
            RelayFrame::Delivered { to, messages } => {
                if send(Input::RelayDelivered {
                    generation,
                    to,
                    messages,
                }) {
                    return;
                }
            }
            RelayFrame::Pong => pong_by = Instant::now() + IDLE,
            RelayFrame::Ping
            | RelayFrame::Hello { .. }
            | RelayFrame::Proof { .. }
            | RelayFrame::Open { .. }
            | RelayFrame::Store { .. }
            | RelayFrame::SpoolAck { ids: _ } => {}
        }
    }
}

/// Канал релея как поток движка.
pub(crate) struct PipeStream {
    pipe: u64,
    rx: Option<Receiver<Vec<u8>>>,
    buf: Vec<u8>,
    pos: usize,
    out: Out,
}

impl PipeStream {
    /// Две половины одного канала: читатель (байты релея) и писатель (кадры к релею).
    pub(crate) fn pair(
        pipe: u64,
        rx: Receiver<Vec<u8>>,
        out: Out,
    ) -> (Box<dyn Stream>, Box<dyn Stream>) {
        let reader = Box::new(PipeStream {
            pipe,
            rx: Some(rx),
            buf: Vec::new(),
            pos: 0,
            out: out.clone(),
        });
        let writer = Box::new(PipeStream {
            pipe,
            rx: None,
            buf: Vec::new(),
            pos: 0,
            out,
        });
        (reader, writer)
    }
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(rx) = self.rx.as_ref() else {
            return Ok(0); // писатель канала читать не умеет
        };
        if self.pos >= self.buf.len() {
            match rx.recv() {
                Ok(bytes) => {
                    self.buf = bytes;
                    self.pos = 0;
                }
                // Приёмник закрыт: канал закрыт с той стороны или релей упал.
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.buf.len() - self.pos);
        buf[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for chunk in buf.chunks(nodus_protocol::RELAY_CHUNK) {
            self.out
                .send(&RelayFrame::Data {
                    pipe: self.pipe,
                    bytes: chunk.to_vec(),
                })
                .then_some(())
                .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "релей недоступен"))?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Stream for PipeStream {
    fn shutdown(&self) -> io::Result<()> {
        // Двойной Close безвреден: релей молчит про неизвестный канал.
        self.out
            .send(&RelayFrame::Close { pipe: self.pipe })
            .then_some(())
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "релей недоступен"))
    }
}
