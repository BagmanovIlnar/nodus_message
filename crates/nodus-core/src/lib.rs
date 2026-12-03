//! Ядро Nodus: локальное хранилище (SQLCipher), модель данных и «движок» —
//! один поток, владеющий базой. UI и сеть общаются с ним командами и событиями
//! (baseline §16), сами в базу не ходят. Личные чаты шифруются MLS и ходят по
//! TCP — вертикальный срез вех M2–M3 (ADR-008, ADR-011).

mod engine;
mod identity;
mod key;
mod mls;
#[cfg(test)]
mod mls_tests;
pub mod model;
mod net;
mod photo;
mod relay;
mod storage;

pub use engine::{Command, Engine, Error, Event, EventData, Reply, Result, next_event};
pub use identity::{
    DeviceLink, Identity, IdentityInfo, fingerprint, parse_device_link, parse_recovery_words,
    recovery_words, short_id,
};
pub use model::*;
pub use storage::{OwnDevice, SearchHit, Storage, default_db_path, human_len};

/// Текущее время в миллисекундах unix.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Ручки одного движка для проверок на сбои (`Engine::knobs`): без них «упасть
/// ровно между записью в базу и записью в сокет» из теста нельзя. Приложение их
/// не трогает.
#[doc(hidden)]
pub mod backup;
pub mod voice;

pub mod testing {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI64, Ordering};

    pub struct Knobs {
        pub(crate) crash_at: Mutex<Option<&'static str>>,
        /// Группа, где попросили перезаход (тест раскола).
        rejoin: Mutex<Vec<Vec<u8>>>,
        /// Точка, в которой процесс убивают (`Knobs::kill_at`).
        kill_at: Mutex<Option<&'static str>>,
        pub(crate) skip: Mutex<Vec<&'static str>>,
        held: Mutex<Vec<&'static str>>,
        pub(crate) ack_timeout_ms: AtomicI64,
        pub(crate) clock_offset_ms: AtomicI64,
        probe_every_ms: AtomicI64,
        /// Сколько рукопожатий завершилось на прямом (не релейном) соединении.
        pub(crate) direct_handshakes: AtomicI64,
    }

    impl Knobs {
        pub(crate) fn new() -> Self {
            Self {
                crash_at: Mutex::new(None),
                rejoin: Mutex::new(Vec::new()),
                kill_at: Mutex::new(None),
                skip: Mutex::new(Vec::new()),
                held: Mutex::new(Vec::new()),
                ack_timeout_ms: AtomicI64::new(10_000),
                clock_offset_ms: AtomicI64::new(0),
                probe_every_ms: AtomicI64::new(600_000),
                direct_handshakes: AtomicI64::new(0),
            }
        }

        /// Следующий проход движка мимо этой точки заканчивается паникой в его
        /// потоке — как аварийное завершение процесса: память и сокеты
        /// теряются, незакоммиченное откатывается, база остаётся.
        pub fn crash_at(&self, point: &'static str) {
            *self.crash_at.lock().unwrap() = Some(point);
        }

        /// Как [`Knobs::crash_at`], но процесс гибнет на месте (`abort()`, SIGABRT):
        /// честный `kill -9` для инъекций уровня процесса — без очистки, без
        /// закрытых сокетов, с тем, что успело попасть в базу.
        pub fn kill_at(&self, point: &'static str) {
            *self.kill_at.lock().unwrap() = Some(point);
        }

        /// Шаг в этой точке пропускается, пока его не разрешат [`Knobs::allow`]:
        /// так теряют квитанции и сообщения без обрыва соединения.
        pub fn skip_at(&self, point: &'static str) {
            self.skip.lock().unwrap().push(point);
        }

        /// Придержать кадр этого вида, пока его не разрешат [`Knobs::allow`]:
        /// так тест выстраивает порядок событий двух движков (`frame:Welcome`).
        /// Перезайти в группу `group` (id MLS), как после раскола эпохи.
        pub fn rejoin_group(&self, group: &[u8]) {
            self.rejoin.lock().unwrap().push(group.to_vec());
        }

        pub(crate) fn take_rejoin(&self) -> Option<Vec<u8>> {
            self.rejoin.lock().unwrap().pop()
        }

        pub fn hold_at(&self, point: &'static str) {
            self.held.lock().unwrap().push(point);
        }

        pub fn allow(&self, point: &'static str) {
            self.skip.lock().unwrap().retain(|p| *p != point);
            self.held.lock().unwrap().retain(|p| *p != point);
        }

        /// Ждать, пока придержанный кадр не разрешат.
        pub(crate) fn wait_held(&self, point: &str) {
            while self.held.lock().unwrap().contains(&point) {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }

        /// Как часто пробовать напрямую собеседника, с которым говорим через
        /// релей (по умолчанию 10 минут).
        pub fn probe_every(&self, ms: i64) {
            self.probe_every_ms.store(ms, Ordering::Relaxed);
        }

        /// Рукопожатий по прямому соединении (за всё время работы движка).
        pub fn direct_handshakes(&self) -> i64 {
            self.direct_handshakes.load(Ordering::Relaxed)
        }

        pub(crate) fn probe_every_dur(&self) -> std::time::Duration {
            std::time::Duration::from_millis(
                self.probe_every_ms.load(Ordering::Relaxed).max(0) as u64
            )
        }

        /// Пауза до повтора и до «не отправлено» — в миллисекундах (по умолчанию 10 с).
        pub fn ack_timeout(&self, ms: i64) {
            self.ack_timeout_ms.store(ms, Ordering::Relaxed);
        }

        /// Сдвиг часов движка — перекос между машинами.
        pub fn clock_offset(&self, ms: i64) {
            self.clock_offset_ms.store(ms, Ordering::Relaxed);
        }

        /// Точка сбоя пройдена: паника, если она назначена; иначе `true`, если
        /// шаг в ней пропускают.
        pub(crate) fn hit(&self, point: &str) -> bool {
            let kill = {
                let mut at = self.kill_at.lock().unwrap();
                let kill = *at == Some(point);
                if kill {
                    *at = None;
                }
                kill
            };
            if kill {
                eprintln!("nodus: kill -9 в точке «{point}»");
                std::process::abort();
            }
            let fire = {
                let mut at = self.crash_at.lock().unwrap();
                let fire = *at == Some(point);
                if fire {
                    *at = None;
                }
                fire
            };
            if fire {
                panic!("nodus: инъекция сбоя «{point}»");
            }
            self.skip.lock().unwrap().contains(&point)
        }
    }
}
