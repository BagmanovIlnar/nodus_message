//! Транспорт вертикального среза: TCP, кадр = varint длины + postcard
//! (`nodus-protocol`, baseline §5). По проводу ездят приветствия (корневой
//! ключ и креденшел устройства — собеседник по ним проверяет лист MLS),
//! KeyPackage, Welcome и шифротексты MLS.
//! ponytail: без TLS и libp2p — заменяется протоколом baseline §5–6 в M3;
//! пока нет подписанного Hello/Challenge, владение ключом доказывает Ping/Pong
//! внутри MLS, а доверие корневому ключу — приглашение или первое знакомство.

use crate::engine::Input;
use nodus_protocol::framing::{self, Decoder};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;

/// Кадр не больше полезной нагрузки конверта (baseline §14); лимит самого
/// кадрирования — 2 МиБ.
const MAX_FRAME: usize = 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Frame {
    /// Кто подключился. `port` — наш слушатель, чтобы собеседник мог позвонить
    /// в ответ; `fresh` — выдайте новый KeyPackage, даже если мы знакомы.
    Hello {
        aid: Vec<u8>,
        name: String,
        port: u16,
        fresh: bool,
        /// Корневой открытый ключ (32) и protobuf `DeviceCredential`.
        root: Vec<u8>,
        credential: Vec<u8>,
    },
    /// Ответ звонившему: наш KeyPackage (лист подписан ключом устройства из
    /// `credential`) и те же ключи, что в приветствии.
    KeyPackage {
        aid: Vec<u8>,
        name: String,
        kp: Vec<u8>,
        root: Vec<u8>,
        credential: Vec<u8>,
    },
    /// Уже знакомы: группа есть. `aid` — кто отвечает; звонящий сверит его со
    /// своим чатом и проверит по MLS, что собеседник и вправду владеет ключами.
    Resumed {
        aid: Vec<u8>,
    },
    Welcome(Vec<u8>),
    Mls(Vec<u8>),
    /// «Дай окно шифротекста твоего сообщения `id` с байта `offset`» — не больше
    /// FILE_WINDOW (engine.rs). Скачивает тот, кому файл нужен.
    FileAsk {
        id: i64,
        offset: u64,
    },
    /// Ответ: аутентифицируется ключом из сообщения о файле (оно — внутри MLS).
    FileData {
        id: i64,
        offset: u64,
        data: Vec<u8>,
    },
    /// «Печатает…»: состояния нет, гаснет тайм-аутом у собеседника.
    Typing,
    /// Собеседник прочитал наши сообщения до `up_to` (наша нумерация).
    Read {
        up_to: i64,
    },
    /// Проверенное соединение: «дай свежий KeyPackage — добавляю тебя в группу».
    GroupKeyPackageAsk,
    /// Ответ: наш KeyPackage и креденшел устройства (лист подписан его ключом).
    GroupKeyPackage {
        kp: Vec<u8>,
        credential: Vec<u8>,
    },
    /// Нас добавили в группу: id группы MLS, название, Welcome для нас, состав
    /// `(AID, имя)`, как его знает позвавший, и его креденшел — лист позвавшего
    /// в группе обязан быть подписан его ключом.
    GroupWelcome {
        group: Vec<u8>,
        name: String,
        welcome: Vec<u8>,
        members: Vec<(Vec<u8>, String)>,
        credential: Vec<u8>,
    },
}

pub(crate) fn write(stream: &mut TcpStream, frame: &Frame) -> io::Result<()> {
    let body = postcard::to_stdvec(frame).map_err(io::Error::other)?;
    let mut wire = Vec::with_capacity(body.len() + 5);
    framing::encode(&body, &mut wire).map_err(io::Error::other)?;
    stream.write_all(&wire)
}

/// Следующий кадр; `dec` помнит недошедшие байты между вызовами.
pub(crate) fn read(stream: &mut TcpStream, dec: &mut Decoder) -> io::Result<Frame> {
    let mut buf = [0u8; 16 * 1024];
    loop {
        if let Some(body) = dec.pop() {
            if body.len() > MAX_FRAME {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "кадр больше 1 МиБ",
                ));
            }
            return postcard::from_bytes(&body).map_err(io::Error::other);
        }
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "соединение закрыто",
            ));
        }
        dec.feed(&buf[..n])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    }
}

/// Поток чтения соединения: кадры и обрыв уезжают в движок.
pub(crate) fn spawn_reader(stream: TcpStream, conn_id: u64, tx: mpsc::Sender<Input>) {
    std::thread::Builder::new()
        .name("nodus-reader".into())
        .spawn(move || {
            let mut stream = stream;
            let mut dec = Decoder::new();
            loop {
                match read(&mut stream, &mut dec) {
                    Ok(frame) => {
                        if tx.send(Input::Frame(conn_id, frame)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        eprintln!("nodus: соединение {conn_id} закрыто: {e}");
                        let _ = tx.send(Input::Closed(conn_id));
                        break;
                    }
                }
            }
        })
        .expect("не удалось запустить поток чтения");
}
