//! Клиент релея (ADR‑029): одно соединение к релею, по нему — каналы к другим
//! AID. Канал для движка — такой же [`Stream`], как TCP-сокет: по нему идёт
//! обычное рукопожатие ADR‑028 и MLS, релей видит только байты.
//! Потоки: писатель (кадры движка + Ping по простою) и читатель (кадры релея →
//! события движка и байты → каналы). Подпись вызова релея делает движок — ключ
//! устройства из его потока не выходит.

use crate::engine::Input;
use crate::net::Stream;
use nodus_protocol::RelayFrame;
use nodus_protocol::framing::Decoder;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Ping по простою: релей закрывает клиента без кадров на 90 с.
const PING_EVERY: Duration = Duration::from_secs(30);
/// Нет даже Pong — соединение умерло.
const IDLE: Duration = Duration::from_secs(100);

/// Каналы, для которых уйдёт `Open`, но ещё не пришёл `Opened`: `tag → приёмник байтов`.
pub(crate) type PendingSinks = Arc<Mutex<HashMap<u64, Sender<Vec<u8>>>>>;

/// Живое соединение с релеем (для движка).
pub(crate) struct Link {
    /// Кадры к релею.
    pub(crate) out: Sender<RelayFrame>,
    pub(crate) pending: PendingSinks,
    /// Клон сокета: `shutdown` рвёт соединение, когда релей меняют или выключают.
    pub(crate) control: TcpStream,
}

impl Link {
    /// В спул релея: `to` заберёт, когда появится (ADR‑029, M4).
    pub(crate) fn store(&self, to: &[u8], message: i64, bytes: Vec<u8>) -> Result<(), ()> {
        self.out
            .send(RelayFrame::Store {
                to: to.to_vec(),
                message: message.max(0) as u64,
                bytes,
            })
            .map_err(|_| ())
    }

    /// Записи спула получены и обработаны — можно удалить.
    pub(crate) fn spool_ack(&self, ids: Vec<u64>) {
        let _ = self.out.send(RelayFrame::SpoolAck { ids });
    }
}

/// Подключиться к релею; результат — событием (`RelayUp` / `RelayDown`).
pub(crate) fn connect(address: String, generation: u64, tx: mpsc::Sender<Input>) {
    std::thread::Builder::new()
        .name("nodus-relay-dial".into())
        .spawn(move || match crate::engine::dial(&address) {
            Ok(stream) => {
                let link = start(stream, generation, tx.clone());
                let _ = tx.send(Input::RelayUp { generation, link });
            }
            Err(e) => {
                let _ = tx.send(Input::RelayDown {
                    generation,
                    reason: Some(crate::engine::human_io(&e)),
                });
            }
        })
        .expect("не удалось запустить поток подключения к релею");
}

fn encode(frame: &RelayFrame, out: &mut Vec<u8>) -> io::Result<()> {
    nodus_protocol::relay::encode(frame, out).map_err(io::Error::other)
}

fn read(stream: &mut TcpStream, dec: &mut Decoder) -> io::Result<RelayFrame> {
    let mut buf = [0u8; 16 * 1024];
    loop {
        if let Some(body) = dec.pop() {
            return postcard::from_bytes(&body).map_err(io::Error::other);
        }
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "релей закрыл соединение",
            ));
        }
        dec.feed(&buf[..n]).map_err(io::Error::other)?;
    }
}

/// Потоки соединения; `Link` — движку.
fn start(mut stream: TcpStream, generation: u64, tx: mpsc::Sender<Input>) -> Link {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let pending: PendingSinks = Default::default();
    let control = match stream.try_clone() {
        Ok(c) => c,
        Err(e) => {
            // Сокет уходит в Link и закрывается вместе с ним
            let _ = tx.send(Input::RelayDown {
                generation,
                reason: Some(e.to_string()),
            });
            return Link {
                out: mpsc::channel().0,
                pending,
                control: stream,
            };
        }
    };
    let (out, rx) = mpsc::channel::<RelayFrame>();
    if let Ok(mut writer) = stream.try_clone() {
        std::thread::Builder::new()
            .name("nodus-relay-write".into())
            .spawn({
                move || loop {
                    let frame = match rx.recv_timeout(PING_EVERY) {
                        Ok(f) => f,
                        Err(mpsc::RecvTimeoutError::Timeout) => RelayFrame::Ping,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let mut wire = Vec::new();
                    if encode(&frame, &mut wire).is_err() || writer.write_all(&wire).is_err() {
                        break;
                    }
                }
            })
            .expect("не удалось запустить поток записи к релею");
    }
    let _ = stream.set_read_timeout(Some(IDLE));
    std::thread::Builder::new()
        .name("nodus-relay-read".into())
        .spawn({
            let (pending, out) = (pending.clone(), out.clone());
            move || reader(&mut stream, generation, tx, pending, out)
        })
        .expect("не удалось запустить поток чтения релея");
    Link {
        out,
        pending,
        control,
    }
}

fn reader(
    stream: &mut TcpStream,
    generation: u64,
    tx: mpsc::Sender<Input>,
    pending: PendingSinks,
    out: Sender<RelayFrame>,
) {
    let mut dec = Decoder::new();
    let mut sinks: HashMap<u64, Sender<Vec<u8>>> = HashMap::new();
    let send = |i: Input| tx.send(i).is_err();
    loop {
        let frame = match read(stream, &mut dec) {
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
            RelayFrame::Joined(aid) => {
                if send(Input::RelayJoined { generation, aid }) {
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
                    let _ = out.send(RelayFrame::Close { pipe });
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
            RelayFrame::Pong
            | RelayFrame::Ping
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
    out: Sender<RelayFrame>,
}

impl PipeStream {
    /// Две половины одного канала: читатель (байты релея) и писатель (кадры к релею).
    pub(crate) fn pair(
        pipe: u64,
        rx: Receiver<Vec<u8>>,
        out: Sender<RelayFrame>,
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
                .send(RelayFrame::Data {
                    pipe: self.pipe,
                    bytes: chunk.to_vec(),
                })
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "релей недоступен"))?;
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
            .send(RelayFrame::Close { pipe: self.pipe })
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "релей недоступен"))
    }
}
