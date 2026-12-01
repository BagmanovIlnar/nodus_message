//! Транспорт личных чатов: TCP, кадр = varint длины + postcard
//! (`nodus-protocol`, baseline §5). Рукопожатие baseline §6 — подписанные
//! ключом устройства Hello/HelloAck/Challenge (ADR‑028), затем KeyPackage,
//! Welcome и шифротексты MLS; доверие корневому ключу — приглашение или
//! первое знакомство. Тот же кадровый поток ходит и по каналу релея (ADR‑029,
//! [`crate::relay`]): соединение движка — любой [`Stream`].
//! ponytail: без TLS и libp2p — у libp2p 0.57 нет выпущенного libp2p-stream;
//! содержимое всё равно едет внутри MLS, а NAT закрывает релей.

use crate::engine::Input;
use nodus_protocol::framing::{self, Decoder};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc;

/// Поток соединения движка: TCP-сокет или канал релея. Читатель и писатель —
/// разные потоки, поэтому `shutdown` по общей ссылке.
pub(crate) trait Stream: Read + Write + Send {
    fn shutdown(&self) -> io::Result<()>;
}

impl Stream for TcpStream {
    fn shutdown(&self) -> io::Result<()> {
        TcpStream::shutdown(self, Shutdown::Both)
    }
}

/// Кадр не больше полезной нагрузки конверта (baseline §14); лимит самого
/// кадрирования — 2 МиБ.
const MAX_FRAME: usize = 1024 * 1024;

/// Собеседник диалога для нового устройства: `(AID, корень, id устройства при
/// знакомстве, адрес)`.
pub(crate) type PeerId = (Vec<u8>, Vec<u8>, Vec<u8>, Option<String>);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Frame {
    /// Кто подключился: подписанный ключом устройства protobuf `Hello`
    /// (baseline §6) и неподписанные подсказки — корневой открытый ключ (32,
    /// AID — его хэш), имя, `port` нашего слушателя для ответного звонка;
    /// `fresh` — выдайте новый KeyPackage, даже если мы знакомы.
    Hello {
        signed: Vec<u8>,
        root: Vec<u8>,
        name: String,
        port: u16,
        fresh: bool,
    },
    /// Ответ звонившему: наш подписанный `Hello`, те же подсказки и подпись
    /// вызова по обоим приветствиям (`NODUS-CHALLENGE-v1`).
    HelloAck {
        signed: Vec<u8>,
        root: Vec<u8>,
        name: String,
        port: u16,
        challenge: Vec<u8>,
    },
    /// Подпись вызова звонившего — по обоим приветствиям, ключом устройства.
    Challenge {
        signature: Vec<u8>,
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
    /// Медиа звонка (M8): µ-law 16 кГц, 20 мс, шифровано ключом из `CallOffer`
    /// (nonce = номер звонка + `seq`); принимается только при активном звонке.
    Media {
        call: i64,
        seq: u32,
        data: Vec<u8>,
    },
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
    /// Собеседник прочитал наши сообщения до `up_to` — нумерация устройства
    /// `device` (у каждого своего своя).
    Read {
        device: Option<Vec<u8>>,
        up_to: i64,
    },
    /// «Печатает…» в группе `group` (id группы MLS): уходит всем, с кем мы
    /// соединены, как сообщения группы; отправитель — участник.
    GroupTyping {
        group: Vec<u8>,
    },
    /// «Вас исключили из группы `group»`: коммит новой эпохи исключённый прочитать
    /// не может (MLS), поэтому исключивший говорит об этом сам — по проверенному
    /// соединению, будучи участником группы, как мы её знаем.
    GroupRemoved {
        group: Vec<u8>,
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
    /// Новое устройство аккаунта или знакомого добавлено в группу `kind`
    /// (0 — диалог, 1 — группа, 2 — «группа аккаунта», только свои устройства):
    /// Welcome, чат `conv`, как его знает добавивший (id у него — novosое
    /// устройство перенесёт базу и узнает те же id), название; для диалога —
    /// кем собеседник `(AID, корень, id устройства, адрес)` и ключи его
    /// устройств; для группы — состав и администраторы; `credential` — лист
    /// добавившего.
    SyncWelcome {
        conv: i64,
        kind: u8,
        title: String,
        welcome: Vec<u8>,
        peer: Option<PeerId>,
        devices: Vec<Vec<u8>>,
        members: Vec<(Vec<u8>, String)>,
        admins: Vec<Vec<u8>>,
        credential: Vec<u8>,
    },
    /// Кусок зашифрованной копии базы для нового устройства аккаунта
    /// (`last` — последний); пароль к ней уже ушёл внутри MLS (`App::SyncKey`).
    SyncBackup {
        data: Vec<u8>,
        last: bool,
    },
    /// Новое устройство просит доступ к аккаунту: его одноразовый ключ (корень
    /// ему запечатают на ECDH с одноразовым ключом старого — `identity::pair_key`)
    /// и имя; ключ устройства уже доказан рукопожатием. Старое показывает
    /// запрос пользователю.
    PairRequest {
        epk: Vec<u8>,
        name: String,
    },
    /// Доступ разрешён: наш одноразовый ключ и корень аккаунта, запечатанный
    /// ключом канала привязки. Ссылка привязки — одноразовая.
    PairAccept {
        epk: Vec<u8>,
        sealed: Vec<u8>,
    },
    /// В доступе отказано.
    PairDeny,
    /// «Моя группа `group` разошлась с вашей (одновременные коммиты): убери мой
    /// лист и добавь заново» — по проверенному соединению от участника группы.
    GroupRejoin {
        group: Vec<u8>,
    },
}

pub(crate) fn write(stream: &mut impl Write, frame: &Frame) -> io::Result<()> {
    stream.write_all(&encode(frame)?)
}

/// Кадр в байты провода — как уходит в сокет (спул релея хранит именно это).
pub(crate) fn encode(frame: &Frame) -> io::Result<Vec<u8>> {
    let body = postcard::to_stdvec(frame).map_err(io::Error::other)?;
    let mut wire = Vec::with_capacity(body.len() + 5);
    framing::encode(&body, &mut wire).map_err(io::Error::other)?;
    Ok(wire)
}

/// Следующий кадр; `dec` помнит недошедшие байты между вызовами.
pub(crate) fn read(stream: &mut impl Read, dec: &mut Decoder) -> io::Result<Frame> {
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
pub(crate) fn spawn_reader(stream: Box<dyn Stream>, conn_id: u64, tx: mpsc::Sender<Input>) {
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
