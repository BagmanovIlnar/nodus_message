//! TLS к релею (ADR‑031): релей предъявляет самоподписанный сертификат, клиент
//! при первом подключении запоминает его отпечаток (TOFU, как SSH) и дальше
//! сверяет; другой отпечаток — соединение не устанавливается. Содержимое
//! каналов и так E2EE, TLS прячет от посторонних метаданные: AID, подпись
//! регистрации, кто к какому релею ходит.
//! ponytail: один поток владеет TLS‑соединением (rustls не любит одновременных
//! чтения и записи из разных потоков), поэтому читатель и писатель релея —
//! один поток с опросом по 50 мс.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Поток байтов релея: TCP или TLS поверх TCP.
pub trait Wire: Read + Write + Send {}
impl<T: Read + Write + Send> Wire for T {}
/// Тип потока, который получают сессии релея и клиент.
pub type BoxWire = Box<dyn Wire>;

/// Верхняя граница ожидания: читатель просыпается не реже, чем раз в столько
/// (Ping, простой); запись в очередь будит его сразу (`Wake`).
pub const POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// Труба‑будильник: пишущий стучит (`knock`), читатель ждёт сокет и трубу разом.
#[derive(Clone)]
pub struct Wake {
    tx: std::sync::Arc<std::sync::Mutex<TcpStream>>,
    pub rx: std::sync::Arc<std::sync::Mutex<TcpStream>>,
}

impl Wake {
    pub fn pair() -> io::Result<Self> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let tx = TcpStream::connect(listener.local_addr()?)?;
        let (rx, _) = listener.accept()?;
        tx.set_nonblocking(true)?;
        rx.set_nonblocking(true)?;
        Ok(Self {
            tx: std::sync::Arc::new(std::sync::Mutex::new(tx)),
            rx: std::sync::Arc::new(std::sync::Mutex::new(rx)),
        })
    }

    /// Разбудить читателя (один байт; труба не переполняется — читатель сливает).
    pub fn knock(&self) {
        if let Ok(mut tx) = self.tx.lock() {
            let _ = tx.write_all(&[1]);
        }
    }

    fn drain(&self) {
        let Ok(mut rx) = self.rx.lock() else { return };
        let mut sink = [0u8; 256];
        while rx.read(&mut sink).is_ok_and(|n| n == sink.len()) {}
    }
}

/// Ждать до `timeout`, пока в сокете или трубе появятся данные; `true` — в
/// сокете есть что читать (или его закрыли). Без трубы — просто пауза.
#[cfg(unix)]
pub fn wait_readable(sock: &TcpStream, wake: Option<&Wake>, timeout: std::time::Duration) -> bool {
    use std::os::fd::AsRawFd;
    // Дескриптор трубы живёт в `Wake`,.guard здесь не нужен (и не должен
    // переживать poll — иначе drain не возьмёт ту же блокировку).
    let pipe_fd = wake.and_then(|w| w.rx.lock().ok()).map(|rx| rx.as_raw_fd());
    let mut fds = [
        libc::pollfd {
            fd: sock.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: pipe_fd.unwrap_or(-1),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let n = unsafe {
        libc::poll(
            fds.as_mut_ptr(),
            fds.len() as libc::nfds_t,
            timeout.as_millis() as i32,
        )
    };
    if let Some(w) = wake
        && fds[1].revents & libc::POLLIN != 0
    {
        w.drain();
    }
    n > 0 && fds[0].revents != 0
}

#[cfg(not(unix))]
pub fn wait_readable(sock: &TcpStream, _wake: Option<&Wake>, timeout: std::time::Duration) -> bool {
    let _ = sock;
    std::thread::sleep(timeout);
    true
}

/// Читать кадр, попутно отдавая исходящую очередь: `pending` вызывается после
/// каждого пробуждения и отдаёт байты для записи в поток. `wake` — клон сокета и
/// труба: запись в очередь будит читателя сразу, иначе он просыпается раз в
/// `POLL`. Ошибка снаружи — EOF или сбой сокета; состояние декодера сохраняется.
pub fn read_with<T>(
    stream: &mut dyn Wire,
    dec: &mut crate::framing::Decoder,
    parse: impl Fn(&[u8]) -> io::Result<T>,
    mut pending: impl FnMut() -> Option<Vec<u8>>,
    wake: Option<(&TcpStream, &Wake)>,
) -> io::Result<T> {
    let mut buf = [0u8; 16 * 1024];
    loop {
        if let Some(body) = dec.pop() {
            return parse(&body);
        }
        while let Some(wire) = pending() {
            stream.write_all(&wire)?;
        }
        match stream.read(&mut buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "соединение закрыто",
                ));
            }
            Ok(n) => dec.feed(&buf[..n]).map_err(io::Error::other)?,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                // Данных нет: ждём сокет или будильник, не крутясь.
                match wake {
                    Some((sock, w)) => {
                        wait_readable(sock, Some(w), POLL);
                    }
                    None => std::thread::sleep(POLL),
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// Сертификат и ключ релея (Ed25519, самоподписанный, 10 лет).
pub struct Identity {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

impl Identity {
    /// Новый сертификат «nodus-relay».
    pub fn generate() -> Result<Self, String> {
        let key = rcgen::KeyPair::generate().map_err(|e| e.to_string())?;
        let mut params = rcgen::CertificateParams::new(vec!["nodus-relay".to_owned()])
            .map_err(|e| e.to_string())?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "nodus-relay");
        params.not_after = params
            .not_after
            .checked_add(time::Duration::days(3650))
            .ok_or("срок сертификата")?;
        let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
        Ok(Self {
            cert: cert.der().clone(),
            key: PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        })
    }

    /// `(сертификат DER, ключ PKCS#8 DER)`.
    pub fn to_bytes(&self) -> (Vec<u8>, Vec<u8>) {
        (self.cert.as_ref().to_vec(), self.key.secret_der().to_vec())
    }

    pub fn from_bytes(cert: Vec<u8>, key: Vec<u8>) -> Self {
        Self {
            cert: CertificateDer::from(cert),
            key: PrivateKeyDer::Pkcs8(key.into()),
        }
    }

    /// SHA‑256 сертификата — то, что закрепляет клиент.
    pub fn fingerprint(&self) -> [u8; 32] {
        Sha256::digest(self.cert.as_ref()).into()
    }
}

/// Отпечаток восемью группами по 8 hex, как отпечаток AID.
pub fn hex_fp(fp: &[u8]) -> String {
    let hex: String = fp.iter().map(|b| format!("{b:02x}")).collect();
    (0..8)
        .map(|i| hex[i * 8..i * 8 + 8].to_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Обратно: любая расстановка пробелов/регистра.
pub fn parse_fp(hex: &str) -> Option<[u8; 32]> {
    let clean: String = hex
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if clean.len() != 64 {
        return None;
    }
    let bytes: Vec<u8> = (0..32)
        .map(|i| u8::from_str_radix(&clean[i * 2..i * 2 + 2], 16).ok())
        .collect::<Option<_>>()?;
    bytes.try_into().ok()
}

/// Конфигурация сервера: наш сертификат, клиент без сертификата (он
/// подписывает регистрацию ключом устройства).
pub fn server_config(id: &Identity) -> Result<ServerTls, String> {
    let cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![id.cert.clone()], id.key.clone_key())
        .map_err(|e| format!("сертификат релея: {e}"))?;
    Ok(Arc::new(cfg))
}

/// Готовая конфигурация сервера (общая для всех сессий).
pub type ServerTls = Arc<rustls::ServerConfig>;

/// Серверная сторона: первый обмен сделает рукопожатие.
pub fn server(tcp: TcpStream, cfg: &ServerTls) -> io::Result<BoxWire> {
    let conn = rustls::ServerConnection::new(cfg.clone()).map_err(io::Error::other)?;
    Ok(Box::new(rustls::StreamOwned::new(conn, tcp)))
}

/// Что клиент узнал о сертификате: отпечаток и не совпал ли он с закреплённым.
#[derive(Debug, Default)]
pub struct Seen {
    pub fingerprint: Mutex<Option<[u8; 32]>>,
    pub mismatch: AtomicBool,
}

/// Клиентская конфигурация: любой сертификат, но если `pin` задан — только с
/// таким отпечатком. `seen` заполняется при проверке.
pub fn client_config(pin: Option<[u8; 32]>) -> (Arc<rustls::ClientConfig>, Arc<Seen>) {
    let seen = Arc::new(Seen::default());
    let verifier = Arc::new(PinVerifier {
        pin,
        seen: seen.clone(),
    });
    let cfg = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    (Arc::new(cfg), seen)
}

/// Клиентская сторона с рукопожатием сразу; `host` — только для SNI.
/// Ошибка `InvalidData` с текстом «отпечаток» — закреплённый не совпал.
pub fn client(
    mut tcp: TcpStream,
    host: &str,
    pin: Option<[u8; 32]>,
) -> io::Result<(BoxWire, [u8; 32])> {
    let (cfg, seen) = client_config(pin);
    let name = ServerName::try_from(host.to_owned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "имя релея"))?;
    let mut conn = rustls::ClientConnection::new(cfg, name).map_err(io::Error::other)?;
    // Рукопожатие сейчас, а не при первом кадре: ошибку видно здесь.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let done = match conn.complete_io(&mut tcp) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() > deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "рукопожатие TLS"));
                }
                std::thread::sleep(POLL);
                continue;
            }
            Err(e) => {
                if seen.mismatch.load(Ordering::Relaxed) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "отпечаток релея не совпадает с закреплённым",
                    ));
                }
                return Err(e);
            }
        };
        if done.0 == 0 && done.1 == 0 && !conn.is_handshaking() {
            break;
        }
        if !conn.is_handshaking() {
            break;
        }
        if std::time::Instant::now() > deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "рукопожатие TLS"));
        }
    }
    let fp = seen.fingerprint.lock().unwrap().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "релей не предъявил сертификат")
    })?;
    Ok((Box::new(rustls::StreamOwned::new(conn, tcp)), fp))
}

#[derive(Debug)]
struct PinVerifier {
    pin: Option<[u8; 32]>,
    seen: Arc<Seen>,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        *self.seen.fingerprint.lock().unwrap() = Some(fp);
        if self.pin.is_some_and(|p| p != fp) {
            self.seen.mismatch.store(true, Ordering::Relaxed);
            return Err(rustls::Error::General(
                "отпечаток релея не совпадает с закреплённым".into(),
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Рукопожатие с самоподписанным сертификатом, закрепление отпечатка и
    /// отказ при другом сертификате; чтение с таймаутом и очередью.
    #[test]
    fn handshake_pin_and_mismatch() {
        let id = Identity::generate().unwrap();
        let cfg = server_config(&id).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let fp = id.fingerprint();
        std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let mut s = server(tcp, &cfg).unwrap();
            let mut buf = [0u8; 16];
            let n = s.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"ping\n");
            s.write_all(b"pong\n").unwrap();
            drop(s); // EOF клиенту
        });
        let tcp = TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let (mut wire, seen) = client(tcp, "127.0.0.1", None).unwrap();
        assert_eq!(seen, fp, "отпечаток видно сразу");
        wire.write_all(b"ping\n").unwrap();
        let mut buf = [0u8; 16];
        let n = wire.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"pong\n");
        assert!(matches!(
            wire.read(&mut buf),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof
        ));
        assert_eq!(hex_fp(&fp).split(' ').count(), 8);
        assert_eq!(parse_fp(&hex_fp(&fp)), Some(fp));
        assert_eq!(parse_fp(""), None);
        // Закреплён другой — не соединяемся (сервер с иным сертификатом).
        let other = server_config(&Identity::generate().unwrap()).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let mut s = server(tcp, &other).unwrap();
            let _ = s.read(&mut [0u8; 16]); // рукопожатие и отказ клиента
        });
        let tcp = TcpStream::connect(addr).unwrap();
        let err = client(tcp, "127.0.0.1", Some([9; 32])).err().unwrap();
        assert!(err.to_string().contains("отпечаток"), "{err}");
        // Файлы сертификата ходят по кругу.
        let (c, k) = id.to_bytes();
        assert_eq!(Identity::from_bytes(c, k).fingerprint(), fp);
    }

    /// `read_with` переживает таймауты посреди кадра, пишет очередь и просыпается
    /// по будильнику.
    #[test]
    fn read_with_queue_and_wake() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut a = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut b, _) = listener.accept().unwrap();
        a.set_read_timeout(Some(std::time::Duration::from_millis(10)))
            .unwrap();
        b.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut wire = Vec::new();
        crate::framing::encode(b"hello", &mut wire).unwrap();
        let t = std::thread::spawn({
            let wire = wire.clone();
            move || {
                b.write_all(&wire[..2]).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(150));
                b.write_all(&wire[2..]).unwrap();
                let mut buf = [0u8; 64];
                let n = b.read(&mut buf).unwrap();
                buf[..n].to_vec()
            }
        });
        let mut dec = crate::framing::Decoder::new();
        let wake = Wake::pair().unwrap();
        let sock = a.try_clone().unwrap();
        // Очередь: первый раз — байты в поток.
        let queue = std::sync::Mutex::new(Some(b"queue".to_vec()));
        let got: String = read_with(
            &mut a,
            &mut dec,
            |b| Ok(String::from_utf8_lossy(b).to_string()),
            || queue.lock().unwrap().take(),
            Some((&sock, &wake)),
        )
        .unwrap();
        assert_eq!(got, "hello");
        let echoed = t.join().unwrap();
        assert_eq!(echoed, b"queue", "очередь ушла в поток");
        // Собеседник закрылся — честный EOF, а не зависание.
        drop(echoed);
        let err = read_with(
            &mut a,
            &mut dec,
            |b| Ok(String::from_utf8_lossy(b).to_string()),
            || None,
            Some((&sock, &wake)),
        )
        .err()
        .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }
}
