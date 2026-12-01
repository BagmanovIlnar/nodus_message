//! Защищённый канал личных чатов — MLS (ADR-008): личный ключ устройства,
//! KeyPackage и по одной группе на собеседника. Состояние MLS лежит в той же
//! базе, что сообщения, и меняется в тех же транзакциях (ADR-011).

use crate::engine::Error;
use crate::storage;
use nodus_protocol::nodus::protocol::v1::DeviceCredential;
use openmls::prelude::tls_codec::{Deserialize, Serialize};
use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::RustCrypto;
use openmls_sqlite_storage::{Codec, SqliteStorageProvider};
use openmls_traits::OpenMlsProvider;
use prost::Message as _;
use rusqlite::Connection;
use std::collections::HashMap;
use std::rc::Rc;

/// Набор из ADR-008.
pub(crate) const SUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;

/// Ключи файла: key, nonce, sha256, длина.
pub(crate) type FileKeys = (Vec<u8>, Vec<u8>, Vec<u8>, u64);

/// Сообщение для догоняющего своего устройства: как лежит у отправляющего.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct CatchUp {
    pub sender: String,
    pub at: i64,
    pub text: String,
    pub remote_id: i64,
    pub edited: bool,
    pub forwarded_from: Option<String>,
    /// JSON вложения (`Attachment`).
    pub attachment: Option<String>,
    pub sender_aid: Option<Vec<u8>>,
    pub sender_device: Option<Vec<u8>>,
    /// Файл: ключ, nonce, sha256, длина.
    pub file: Option<FileKeys>,
    pub reactions: Vec<(String, Vec<u8>)>,
}

/// Разобранный кадр: группа, AID и устройство отправителя, содержимое, коммит.
pub(crate) type Decrypted = (GroupId, Vec<u8>, Option<Vec<u8>>, Option<App>, bool);
/// Неразобранный кадр: группа, его эпоха, ключ устройства коммитера (для
/// публичного кадра).
pub(crate) type Suspect = (GroupId, u64, Option<Vec<u8>>);

/// То, что ездит внутри зашифрованных сообщений MLS (postcard).
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) enum App {
    /// `id` — номер сообщения у отправителя: по нему собеседник шлёт квитанцию
    /// и отбрасывает повторы доставки.
    Text {
        id: i64,
        text: String,
        /// Отправитель уже правил текст до доставки.
        edited: bool,
        /// Переслано из другого чата — от кого.
        forwarded_from: Option<String>,
    },
    /// Вложение: открытый файл не здесь, а окнами по соединению (FileAsk/
    /// FileData) под одноразовым ключом из этого сообщения; `sha256` —
    /// хэш открытого файла, `len` — его длина. `text` — подпись.
    File {
        id: i64,
        text: String,
        name: String,
        /// 0 — документ, 1 — картинка, 2 — голосовое (см. `model::FileKind`).
        kind: u8,
        /// Длительность голосового, мс (иначе 0).
        duration_ms: u32,
        len: u64,
        key: Vec<u8>,
        nonce: Vec<u8>,
        sha256: Vec<u8>,
    },
    Ack {
        id: i64,
    },
    /// Звонок 1:1 (M8): предложение — ключ медиа едет внутри MLS, сами кадры
    /// медиа — по тому же соединению и по UDP (кандидаты `cands` — «адрес:порт»,
    /// ADR‑031), но вне MLS, шифром с этим ключом.
    CallOffer {
        id: i64,
        key: Vec<u8>,
        cands: Vec<String>,
    },
    CallAnswer {
        id: i64,
        cands: Vec<String>,
    },
    /// Поздний кандидат (STUN ответил после предложения) или ICE‑ trickle.
    CallCand {
        id: i64,
        cand: String,
    },
    /// Положил трубку, отказался, занято.
    CallEnd {
        id: i64,
    },
    /// Квитанция в группе — всем (дойдёт пересылкой), но только про сообщения
    /// `to`: `id` — его номер, `read` — прочитано, а не просто доставлено.
    GroupAck {
        to: Vec<u8>,
        /// Устройство автора (нумерация у каждого своя).
        dev: Option<Vec<u8>>,
        id: i64,
        read: bool,
    },
    /// Реакция на сообщение `to` (AID автора) с номером `id` у автора;
    /// `None` — снять. Свои реакции автору не нужны: они и так в его базе.
    React {
        to: Vec<u8>,
        dev: Option<Vec<u8>>,
        id: i64,
        emoji: Option<String>,
    },
    /// Закреп в группе: сообщение `(to`, `id`) автора — как для реакции; `to`
    /// пуст — открепить. Состав закрепа общий, ставит его тот, кто закрепил.
    Pin {
        to: Vec<u8>,
        dev: Option<Vec<u8>>,
        id: i64,
    },
    /// Правка и удаление своего сообщения — по его номеру у отправителя.
    Edit {
        id: i64,
        text: String,
    },
    Delete {
        id: i64,
    },
    /// Проверка после установления соединения: звонящий шлёт `Ping`, владеющий
    /// ключами группы отвечает `Pong` с тем же числом. Адресу из сети не верим.
    Ping {
        n: i64,
    },
    Pong {
        n: i64,
    },
    /// Участник покидает группу; MLS не даёт исключить себя коммитом, поэтому
    /// удаляет его тот из оставшихся, у кого наименьший AID.
    Leave,
    /// Имена участников группы — кем их знает тот, кто последним менял состав.
    Roster(Vec<(Vec<u8>, String)>),
    /// Администраторы группы — состав подписан самим MLS (отправитель — участник).
    Admins(Vec<Vec<u8>>),
    /// Пароль копии базы, которая сейчас придёт новому устройству аккаунта
    /// кадром `SyncBackup` (по этому соединению).
    SyncKey(String),
    // --- Синхронизация между своими устройствами («группа аккаунта», ADR‑032) ---
    /// «Что было после?»: `(чат, время последнего сообщения у спросившего)` —
    /// устройства, у которых есть более поздние сообщения, отвечают `SyncMessages`.
    SyncNeed {
        marks: Vec<(i64, i64)>,
    },
    /// Сообщения чата после метки спросившего (до 200 за раз; `to` — его ключ).
    /// Полный пакет → спросивший спрашивает снова.
    SyncMessages {
        to: Vec<u8>,
        conv: i64,
        items: Vec<CatchUp>,
    },
    /// Настройка изменена на другом устройстве (`SYNC_SETTINGS` в движке).
    SyncSetting {
        key: String,
        value: String,
    },
    /// Чат прочитан до `up_to` (наша нумерация — общая после снимка).
    SyncRead {
        conv: i64,
        up_to: i64,
    },
    /// Чат удалён на другом устройстве: удалить и выйти из группы.
    SyncDelete {
        conv: i64,
    },
    /// Собеседник прочитал/получил наши сообщения до `up_to` — квитанция
    /// пришла на другое устройство; `from` — кто прочитал (в группе).
    SyncReceipt {
        conv: i64,
        up_to: i64,
        read: bool,
        from: Option<Vec<u8>>,
    },
    /// Черновик: `None` — пустой.
    SyncDraft {
        conv: i64,
        text: Option<String>,
    },
    /// Флаг чата: 0 закреп, 1 без звука, 2 блокировка, 3 «код сверен».
    SyncFlag {
        conv: i64,
        flag: u8,
        on: bool,
    },
    /// Отзыв своего устройства: выполняет только устройство `by` (наименьший
    /// ключ среди устройств в сети на взгляд просящего) — иначе два коммита на
    /// одну эпоху раскалывают группу.
    RevokeOwn {
        target: Vec<u8>,
        by: Vec<u8>,
    },
    /// Состояние сообщения `(устройство-отправитель, номер)` изменилось на
    /// устройстве-отправителе (доставлено/прочитано) — зеркалим на своих.
    SyncState {
        conv: i64,
        id: i64,
        state: i64,
    },
}

// --- Провайдер: RustCrypto + наше SQLite-соединение --------------------------

/// JSON-кодек для blob'ов провайдера (как в тестах openmls_sqlite_storage).
#[derive(Default)]
struct JsonCodec;

impl Codec for JsonCodec {
    type Error = serde_json::Error;

    fn to_vec<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(value)
    }

    fn from_slice<T: serde::de::DeserializeOwned>(slice: &[u8]) -> Result<T, Self::Error> {
        serde_json::from_slice(slice)
    }
}

type Store = SqliteStorageProvider<JsonCodec, Rc<Connection>>;

/// `OpenMlsRustCrypto` умеет только память — собираем свой провайдер.
struct Provider {
    crypto: RustCrypto,
    storage: Store,
}

impl OpenMlsProvider for Provider {
    type CryptoProvider = RustCrypto;
    type RandProvider = RustCrypto;
    type StorageProvider = Store;

    fn storage(&self) -> &Store {
        &self.storage
    }

    fn crypto(&self) -> &RustCrypto {
        &self.crypto
    }

    fn rand(&self) -> &RustCrypto {
        &self.crypto
    }
}

pub(crate) struct Mls {
    provider: Provider,
    keys: SignatureKeyPair,
    credential: CredentialWithKey,
    /// Идентификатор аккаунта: `SHA-256("NODUS-AID-v1" ‖ открытый корневой ключ)`.
    pub(crate) aid: Vec<u8>,
    /// Корневой открытый ключ и креденшел устройства — уходят в приветствии,
    /// чтобы собеседник проверил, чем подписан наш лист MLS.
    root: [u8; 32],
    device: DeviceCredential,
    /// Seed ключа устройства: им подписаны приветствия и вызовы рукопожатия.
    seed: [u8; 32],
    /// Группы, с которыми работали в этом запуске; остальные читаются из базы.
    groups: HashMap<GroupId, MlsGroup>,
}

/// Таблицы OpenMLS — в нашей базе (те же файл и ключ).
pub(crate) fn init_storage(conn: &mut Connection) -> Result<(), Error> {
    SqliteStorageProvider::<JsonCodec, _>::new(conn)
        .run_migrations()
        .map_err(|e| Error::Migration(format!("openmls: {e}")))
}

/// Имя, которое видит собеседник: настройка `profile.name`, иначе имя
/// пользователя ОС.
pub(crate) fn display_name(conn: &Connection) -> String {
    let set = storage::read_settings(conn)
        .ok()
        .and_then(|s| s.get("profile.name").cloned())
        .unwrap_or_default();
    let os = dirs::home_dir()
        .and_then(|h| h.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    storage::clean_name(if set.trim().is_empty() { &os } else { &set })
}

impl Mls {
    /// Личный ключ берётся из базы или создаётся при первом запуске.
    pub(crate) fn new(conn: Rc<Connection>) -> Result<Self, Error> {
        let provider = Provider {
            crypto: RustCrypto::default(),
            storage: SqliteStorageProvider::new(conn.clone()),
        };
        // Лист MLS подписывает ключ устройства; AID — по корневому ключу (baseline §3).
        let (identity, device) = crate::identity::Identity::load_or_create(&conn)?;
        let keys = SignatureKeyPair::from_raw(
            SUITE.signature_algorithm(),
            device.seed().to_vec(),
            device.public_key().to_vec(),
        );
        let aid = identity.aid.to_vec();
        let credential = CredentialWithKey {
            credential: BasicCredential::new(aid.clone()).into(),
            signature_key: keys.to_public_vec().into(),
        };
        let root = identity.public_key();
        let seed = device.seed();
        Ok(Self {
            provider,
            keys,
            credential,
            aid,
            root,
            device: device.credential,
            seed,
            groups: HashMap::new(),
        })
    }

    pub(crate) fn root(&self) -> &[u8; 32] {
        &self.root
    }

    /// Креденшел устройства в байтах protobuf — для приветствия.
    pub(crate) fn credential_bytes(&self) -> Vec<u8> {
        self.device.encode_to_vec()
    }

    /// Креденшел устройства — для подписанного приветствия.
    pub(crate) fn device(&self) -> &DeviceCredential {
        &self.device
    }

    /// Подпись ключом устройства: приветствие и вызов рукопожатия (baseline §6).
    pub(crate) fn sign_device(&self, payload: &[u8]) -> Result<Vec<u8>, Error> {
        use ed25519_dalek::Signer;
        Ok(ed25519_dalek::SigningKey::from_bytes(&self.seed)
            .sign(payload)
            .to_bytes()
            .to_vec())
    }

    /// Свежий KeyPackage для того, кто хочет добавить нас в группу.
    pub(crate) fn key_package(&self) -> Result<Vec<u8>, Error> {
        let bundle = KeyPackage::builder()
            .build(SUITE, &self.provider, &self.keys, self.credential.clone())
            .map_err(mls_err)?;
        bundle
            .key_package()
            .tls_serialize_detached()
            .map_err(mls_err)
    }

    /// Новая группа с одним собеседником: `(id группы, его AID, Welcome)`.
    /// `peer` — креденшел из его приветствия: лист в KeyPackage обязан быть
    /// подписан ключом устройства из него (иначе нам прислали чужой лист).
    pub(crate) fn create_group(
        &mut self,
        key_package: &[u8],
        peer: &DeviceCredential,
    ) -> Result<(GroupId, Vec<u8>, Vec<u8>), Error> {
        let kp = key_package_checked(self.provider.crypto(), key_package)?;
        let leaf = kp.leaf_node();
        check_leaf(leaf.signature_key().as_slice(), leaf.credential(), peer)?;
        let peer = aid_of(leaf.credential())?;
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            .use_ratchet_tree_extension(true)
            .build();
        let mut group = MlsGroup::new(&self.provider, &self.keys, &config, self.credential.clone())
            .map_err(mls_err)?;
        let (_commit, welcome, _info) = group
            .add_members(&self.provider, &self.keys, &[kp])
            .map_err(mls_err)?;
        group
            .merge_pending_commit(&self.provider)
            .map_err(mls_err)?;
        let id = group.group_id().clone();
        let welcome = welcome.tls_serialize_detached().map_err(mls_err)?;
        self.groups.insert(id.clone(), group);
        Ok((id, peer, welcome))
    }

    /// Вступить в группу по Welcome; возвращает id группы. Лист позвавшего
    /// (`peer` — креденшел из его приветствия) обязан быть подписан его ключом.
    ///
    /// Группа с таким id уже есть — нас добавили в неё заново (повторный вход
    /// после исключения или расхождения): старое состояние заменяется. Старый
    /// Welcome повторно не сработает — KeyPackage одноразовый.
    pub(crate) fn join(
        &mut self,
        welcome: &Welcome,
        peer: &DeviceCredential,
    ) -> Result<GroupId, Error> {
        let config = MlsGroupJoinConfig::builder()
            .use_ratchet_tree_extension(true)
            .build();
        let group = StagedWelcome::build_from_welcome(&self.provider, &config, welcome.clone())
            .map_err(mls_err)?
            .replace_old_group()
            .build()
            .map_err(mls_err)?
            .into_group(&self.provider)
            .map_err(mls_err)?;
        // Позвавший обязан быть в группе с листом, подписанным его ключом
        // (в личном чате он единственный, кого сверяем).
        if !group
            .members()
            .any(|m| check_leaf(&m.signature_key, &m.credential, peer).is_ok())
        {
            return Err(Error::Mls("в группе нет позвавшего".into()));
        }
        let id = group.group_id().clone();
        self.groups.insert(id.clone(), group);
        Ok(id)
    }

    /// Группа больше не нужна (проиграла одновременный звонок): состояние стирается.
    pub(crate) fn forget(&mut self, id: &GroupId) -> Result<(), Error> {
        let mut group = match self.groups.remove(id) {
            Some(group) => group,
            None => match MlsGroup::load(self.provider.storage(), id)? {
                Some(group) => group,
                None => return Ok(()),
            },
        };
        group.delete(self.provider.storage()).map_err(mls_err)
    }

    /// AID второго участника парной группы.
    /// AID собеседника диалога: первый участник **другого** аккаунта (свои
    /// устройства тоже бывают листьями группы).
    pub(crate) fn peer_of(&mut self, id: &GroupId) -> Result<Vec<u8>, Error> {
        let me = self.aid.clone();
        let Self {
            groups, provider, ..
        } = self;
        let group = group_mut(groups, provider, id)?;
        group
            .members()
            .find(|m| aid_of(&m.credential).is_ok_and(|a| a != me))
            .map(|m| aid_of(&m.credential))
            .ok_or_else(|| Error::Mls("в группе нет собеседника".into()))?
    }

    pub(crate) fn encrypt(&mut self, id: &GroupId, app: &App) -> Result<Vec<u8>, Error> {
        let bytes = postcard::to_stdvec(app).map_err(wire_err)?;
        let Self {
            groups,
            provider,
            keys,
            ..
        } = self;
        group_mut(groups, provider, id)?
            .create_message(provider, keys, &bytes)
            .map_err(mls_err)?
            .tls_serialize_detached()
            .map_err(mls_err)
    }

    // --- Изменение состава и ключей. Состав — движок (ADR‑027), обновление
    // ключей листа — пока тесты (baseline §20); устройства — M9. ---

    /// Новая группа сразу с составом: `(id, Welcome для всех новых)`. Вступающие
    /// получают одну эпоху — коммит этого добавления никому не нужен.
    pub(crate) fn create_with(
        &mut self,
        members: &[(Vec<u8>, DeviceCredential)],
    ) -> Result<(GroupId, Vec<u8>), Error> {
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            .use_ratchet_tree_extension(true)
            .build();
        let group = MlsGroup::new(&self.provider, &self.keys, &config, self.credential.clone())
            .map_err(mls_err)?;
        let id = group.group_id().clone();
        self.groups.insert(id.clone(), group);
        let (_, welcome) = self.add(&id, members)?;
        Ok((id, welcome))
    }

    /// Добавить участников по их свежим KeyPackage: `(коммит всем, Welcome новым)`.
    /// Лист каждого обязан быть подписан ключом устройства из его креденшела
    /// (иначе нам прислали чужой лист).
    pub(crate) fn add(
        &mut self,
        id: &GroupId,
        members: &[(Vec<u8>, DeviceCredential)],
    ) -> Result<(Vec<u8>, Vec<u8>), Error> {
        let kps = members
            .iter()
            .map(|(kp, cred)| {
                let kp = key_package_checked(self.provider.crypto(), kp)?;
                let leaf = kp.leaf_node();
                check_leaf(leaf.signature_key().as_slice(), leaf.credential(), cred)?;
                Ok(kp)
            })
            .collect::<Result<Vec<_>, Error>>()?;
        self.add_kps(id, &kps)
    }

    /// То же без проверки кто это: тестам состава группы (baseline §20).
    #[cfg(test)]
    pub(crate) fn add_any(
        &mut self,
        id: &GroupId,
        key_packages: &[Vec<u8>],
    ) -> Result<(Vec<u8>, Vec<u8>), Error> {
        let kps = key_packages
            .iter()
            .map(|kp| key_package_checked(self.provider.crypto(), kp))
            .collect::<Result<Vec<_>, _>>()?;
        self.add_kps(id, &kps)
    }

    fn add_kps(&mut self, id: &GroupId, kps: &[KeyPackage]) -> Result<(Vec<u8>, Vec<u8>), Error> {
        let Self {
            groups,
            provider,
            keys,
            ..
        } = self;
        let group = group_mut(groups, provider, id)?;
        let (commit, welcome, _) = group.add_members(provider, keys, kps).map_err(mls_err)?;
        group.merge_pending_commit(provider).map_err(mls_err)?;
        Ok((
            commit.tls_serialize_detached().map_err(mls_err)?,
            welcome.tls_serialize_detached().map_err(mls_err)?,
        ))
    }

    /// Исключить участника с этим AID (себя — «покинуть»): коммит остальным.
    pub(crate) fn remove(&mut self, id: &GroupId, aid: &[u8]) -> Result<Vec<u8>, Error> {
        let Self {
            groups,
            provider,
            keys,
            ..
        } = self;
        let group = group_mut(groups, provider, id)?;
        let target = group
            .members()
            .find(|m| m.credential.serialized_content() == aid)
            .map(|m| m.index)
            .ok_or_else(|| Error::NotFound("участник".into()))?;
        let (commit, _, _) = group
            .remove_members(provider, keys, &[target])
            .map_err(mls_err)?;
        group.merge_pending_commit(provider).map_err(mls_err)?;
        commit.tls_serialize_detached().map_err(mls_err)
    }

    /// Устройства всех листов группы: `(AID, ключ устройства)` — лист подписан им.
    #[expect(clippy::type_complexity, reason = "пара байтовых векторов")]
    pub(crate) fn leaf_devices(&mut self, id: &GroupId) -> Result<Vec<(Vec<u8>, Vec<u8>)>, Error> {
        let Self {
            groups, provider, ..
        } = self;
        Ok(group_mut(groups, provider, id)?
            .members()
            .map(|m| {
                (
                    aid_of(&m.credential).unwrap_or_default(),
                    m.signature_key.clone(),
                )
            })
            .collect())
    }

    /// Исключить из группы устройство с этим ключом (отзыв): коммит остальным.
    pub(crate) fn remove_device(
        &mut self,
        id: &GroupId,
        device_pk: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let Self {
            groups,
            provider,
            keys,
            ..
        } = self;
        let group = group_mut(groups, provider, id)?;
        let target = group
            .members()
            .find(|m| m.signature_key == device_pk)
            .map(|m| m.index)
            .ok_or_else(|| Error::NotFound("устройство".into()))?;
        let (commit, _, _) = group
            .remove_members(provider, keys, &[target])
            .map_err(mls_err)?;
        group.merge_pending_commit(provider).map_err(mls_err)?;
        commit.tls_serialize_detached().map_err(mls_err)
    }

    /// Код безопасности диалога по всем листам: одинаков на каждом устройстве
    /// обеих сторон; меняется, когда у кого-то появляется или уходит устройство.
    pub(crate) fn safety_code(&mut self, id: &GroupId) -> Result<String, Error> {
        let mut leaves = self.leaf_devices(id)?;
        leaves.sort();
        leaves.dedup();
        let mut h = sha2::Sha256::new();
        use sha2::Digest as _;
        h.update(b"NODUS-SAFETY-CODE-v2\0");
        for (aid, pk) in &leaves {
            h.update(aid);
            h.update(pk);
        }
        let digest: [u8; 32] = h.finalize().into();
        Ok(crate::identity::fingerprint(&digest))
    }

    /// Обновить свой ключ листа (коммит с path) — «key update».
    #[cfg(test)]
    pub(crate) fn self_update(&mut self, id: &GroupId) -> Result<Vec<u8>, Error> {
        let Self {
            groups,
            provider,
            keys,
            ..
        } = self;
        let group = group_mut(groups, provider, id)?;
        let bundle = group
            .self_update(provider, keys, LeafNodeParameters::default())
            .map_err(mls_err)?;
        group.merge_pending_commit(provider).map_err(mls_err)?;
        bundle.commit().tls_serialize_detached().map_err(mls_err)
    }

    /// Предложить обновить свой ключ без коммита: его включит тот, кто
    /// закоммитит в этой эпохе следующим.
    #[cfg(test)]
    pub(crate) fn propose_update(&mut self, id: &GroupId) -> Result<Vec<u8>, Error> {
        let Self {
            groups,
            provider,
            keys,
            ..
        } = self;
        let group = group_mut(groups, provider, id)?;
        let (proposal, _) = group
            .propose_self_update(provider, keys, LeafNodeParameters::default())
            .map_err(mls_err)?;
        proposal.tls_serialize_detached().map_err(mls_err)
    }

    /// Номер эпохи группы.
    pub(crate) fn epoch(&mut self, id: &GroupId) -> Result<u64, Error> {
        let Self {
            groups, provider, ..
        } = self;
        Ok(group_mut(groups, provider, id)?.epoch().as_u64())
    }

    /// AID всех участников — состав группы.
    pub(crate) fn aids(&mut self, id: &GroupId) -> Result<Vec<Vec<u8>>, Error> {
        let Self {
            groups, provider, ..
        } = self;
        Ok(group_mut(groups, provider, id)?
            .members()
            .map(|m| m.credential.serialized_content().to_vec())
            .collect())
    }

    /// `(AID, ключ шифрования листа)` всех участников — снимок дерева: у всех
    /// участников одной эпохи снимки обязаны совпадать.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn roster(&mut self, id: &GroupId) -> Result<Vec<(Vec<u8>, Vec<u8>)>, Error> {
        let Self {
            groups, provider, ..
        } = self;
        Ok(group_mut(groups, provider, id)?
            .members()
            .map(|m| {
                (
                    m.credential.serialized_content().to_vec(),
                    m.encryption_key.as_slice().to_vec(),
                )
            })
            .collect())
    }

    /// Расшифровать входящее сообщение; `None` — служебное (коммит, предложение).
    /// Секреты прошлых эпох не хранятся (политика OpenMLS по умолчанию):
    /// опоздавшее сообщение прошлой эпохи не читается — отправитель повторит
    /// его новым шифротекстом в текущей (ADR-022).
    ///
    /// Для приложения возвращается и AID отправителя — по нему группа знает,
    /// кто говорит, а личный чат сверяет его с собеседником.
    /// Кадр, который не разобрался: группа, его эпоха и — для публичного
    /// сообщения (коммит) — ключ устройства отправителя по индексу листа.
    pub(crate) fn suspect(&mut self, wire: &[u8]) -> Result<Option<Suspect>, Error> {
        let Ok(incoming) = MlsMessageIn::tls_deserialize(&mut &wire[..]) else {
            return Ok(None);
        };
        let Ok(message) = incoming.try_into_protocol_message() else {
            return Ok(None);
        };
        let (id, epoch) = (message.group_id().clone(), message.epoch().as_u64());
        let ProtocolMessage::PublicMessage(public) = message else {
            return Ok(Some((id, epoch, None)));
        };
        let Sender::Member(leaf) = public.sender().clone() else {
            return Ok(Some((id, epoch, None)));
        };
        let Self {
            groups, provider, ..
        } = self;
        let Some(member) = group_mut(groups, provider, &id)?.member_at(leaf) else {
            return Ok(None);
        };
        Ok(Some((id, epoch, Some(member.signature_key.clone()))))
    }

    pub(crate) fn decrypt(&mut self, wire: &[u8]) -> Result<Decrypted, Error> {
        let incoming = MlsMessageIn::tls_deserialize(&mut &wire[..]).map_err(mls_err)?;
        let message = incoming.try_into_protocol_message().map_err(mls_err)?;
        let id = message.group_id().clone();
        let Self {
            groups, provider, ..
        } = self;
        let g = group_mut(groups, provider, &id)?;
        let processed = g.process_message(provider, message).map_err(mls_err)?;
        let from = aid_of(processed.credential())?;
        // Устройство отправителя — ключ подписи его листа (креденшел — только AID).
        let device = match processed.sender() {
            Sender::Member(leaf) => g.member_at(*leaf).map(|m| m.signature_key.clone()),
            _ => None,
        };
        // Применённый коммит: состав группы изменился — его доносят опоздавшим.
        let mut applied = false;
        let content = match processed.into_content() {
            ProcessedMessageContent::ApplicationMessage(app) => {
                Some(postcard::from_bytes(&app.into_bytes()).map_err(wire_err)?)
            }
            ProcessedMessageContent::StagedCommitMessage(staged) => {
                group_mut(groups, provider, &id)?
                    .merge_staged_commit(provider, *staged)
                    .map_err(mls_err)?;
                applied = true;
                None
            }
            // Предложение копится в очереди до следующего коммита — тот обязан
            // включить его (в личных чатах предложений пока нет).
            ProcessedMessageContent::ProposalMessage(proposal) => {
                group_mut(groups, provider, &id)?
                    .store_pending_proposal(provider.storage(), *proposal)
                    .map_err(mls_err)?;
                None
            }
            _ => None,
        };
        Ok((id, from, device, content, applied))
    }
}

/// Группа из памяти или из базы.
fn group_mut<'a>(
    groups: &'a mut HashMap<GroupId, MlsGroup>,
    provider: &Provider,
    id: &GroupId,
) -> Result<&'a mut MlsGroup, Error> {
    if !groups.contains_key(id) {
        let loaded = MlsGroup::load(provider.storage(), id)?
            .ok_or_else(|| Error::NotFound("группа".into()))?;
        groups.insert(id.clone(), loaded);
    }
    Ok(groups.get_mut(id).expect("только что вставили"))
}

/// Чужой KeyPackage из байтов — после проверки формы.
fn key_package_checked(crypto: &RustCrypto, key_package: &[u8]) -> Result<KeyPackage, Error> {
    KeyPackageIn::tls_deserialize(&mut &key_package[..])
        .map_err(mls_err)?
        .validate(crypto, ProtocolVersion::Mls10)
        .map_err(mls_err)
}

/// Лист подписан ключом устройства из креденшела и называет тот же AID.
fn check_leaf(
    signature_key: &[u8],
    credential: &Credential,
    peer: &DeviceCredential,
) -> Result<(), Error> {
    if signature_key != peer.device_pk.as_slice() || aid_of(credential)? != peer.aid {
        return Err(Error::Mls(
            "ключ листа MLS не тот, что в креденшеле собеседника".into(),
        ));
    }
    Ok(())
}

/// AID из креденшела: у нас он всегда `BasicCredential`, а его содержимое —
/// это и есть AID.
fn aid_of(credential: &Credential) -> Result<Vec<u8>, Error> {
    if credential.credential_type() != CredentialType::Basic {
        return Err(Error::Mls("креденшел не BasicCredential".into()));
    }
    Ok(credential.serialized_content().to_vec())
}

fn mls_err<E: std::fmt::Display>(e: E) -> Error {
    Error::Mls(e.to_string())
}

fn wire_err<E: std::fmt::Display>(e: E) -> Error {
    Error::Net(format!("внутренний формат сообщения: {e}"))
}
