//! Наборы тестов MLS из baseline §20 — критерий готовности M2: 2, 3 и 10
//! участников, добавление и удаление, повторный вход, обновление ключа,
//! устаревшая эпоха, одновременные коммиты. Настоящий адаптер [`Mls`], у
//! каждого участника своя база SQLCipher.
//!
//! Запуск: `cargo test -p nodus-core --lib`.

use crate::Storage;
use crate::mls::{App, Mls};
use nodus_protocol::nodus::protocol::v1::DeviceCredential;
use openmls::prelude::tls_codec::Deserialize as _;
use openmls::prelude::*;
use prost::Message as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Участник со своей базой: `temp/nodus-mls-<имя>/nodus.db`.
struct Node {
    mls: Mls,
    dir: PathBuf,
    /// Та же база, что у провайдера MLS.
    conn: Rc<rusqlite::Connection>,
}

fn node(name: &str) -> Node {
    let dir = std::env::temp_dir().join(format!("nodus-mls-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let storage = Storage::open_with_key(dir.join("nodus.db").to_str().unwrap(), &[7; 32]).unwrap();
    let conn = Rc::new(storage.into_conn());
    let mls = Mls::new(conn.clone()).unwrap();
    Node { mls, dir, conn }
}

fn nodes(tag: &str, n: usize) -> Vec<Node> {
    (0..n).map(|i| node(&format!("{tag}-{i}"))).collect()
}

/// Открыть базу заново: группы и ключи читаются с диска, кэш групп пуст.
fn reopen(dir: &Path) -> Mls {
    let db = dir.join("nodus.db");
    let storage = Storage::open_with_key(db.to_str().unwrap(), &[7; 32]).unwrap();
    Mls::new(Rc::new(storage.into_conn())).unwrap()
}

/// Креденшел устройства участника — как будто из его приветствия.
fn cred(n: &Node) -> DeviceCredential {
    DeviceCredential::decode(n.mls.credential_bytes().as_slice()).unwrap()
}

/// Welcome из кадра: на проводе он завёрнут в конверт `MlsMessage`.
fn welcome(wire: &[u8]) -> Welcome {
    let MlsMessageBodyIn::Welcome(welcome) = MlsMessageIn::tls_deserialize(&mut &wire[..])
        .unwrap()
        .extract()
    else {
        panic!("ожидали Welcome")
    };
    welcome
}

fn text(n: &mut Node, id: &GroupId, text: &str) -> Vec<u8> {
    n.mls
        .encrypt(
            id,
            &App::Text {
                forwarded_from: None,
                id: 1,
                text: text.to_owned(),
                edited: false,
            },
        )
        .unwrap()
}

/// Куда перезаходить после неразобравшегося кадра: отстали мы — к автору
/// (или любому); отстал отправитель — никому; столкновение двух коммитов —
/// перезаходит больший ключ из пары «наш последний коммит — этот».
#[test]
fn fork_target_picks_the_loser() {
    use crate::engine::fork_target;
    let (a, b) = (vec![1u8], vec![2u8]);
    // Наша эпоха 5, кадр из 7 — мы отстали: перезаходим к автору.
    assert_eq!(
        fork_target(5, 7, Some(a.clone()), Some(&b)),
        Some(a.clone())
    );
    assert_eq!(fork_target(5, 7, None, Some(&b)), None);
    // Кадр из старой эпохи — отстал отправитель.
    assert_eq!(fork_target(5, 3, Some(a.clone()), Some(&b)), None);
    assert_eq!(fork_target(5, 2, Some(a.clone()), Some(&b)), None);
    // Столкновение на эпохе 4→5: наш последний коммит сделал b, пришёл коммит a
    // (a < b) — мы проиграли, перезаходим к a; наоборот — ничего.
    assert_eq!(
        fork_target(5, 4, Some(a.clone()), Some(&b)),
        Some(a.clone())
    );
    assert_eq!(fork_target(5, 4, Some(b.clone()), Some(&a)), None);
    // Тот же коммитёр или неизвестный — ничего.
    assert_eq!(fork_target(5, 4, Some(a.clone()), Some(&a.clone())), None);
    assert_eq!(fork_target(5, 4, Some(a.clone()), Some(&Vec::new())), None);
    assert_eq!(fork_target(5, 4, Some(a), None), None);
}

/// Доставить кадр участнику: текст приложения, `None` для служебного кадра;
/// не расшифровался — паника.
fn accept(n: &mut Node, wire: &[u8]) -> Option<String> {
    match n.mls.decrypt(wire).unwrap() {
        (_, _, _, Some(App::Text { text, .. }), _) => Some(text),
        (_, _, _, Some(_), _) => panic!("ожидали текст"),
        (_, _, _, None, _) => None,
    }
}

/// Группа, где `nodes[0]` — создатель: первого добавляет при создании (это и
/// есть рукопожатие личного чата), остальных — вторым коммитом.
fn group(nodes: &mut [Node]) -> GroupId {
    let creator = cred(&nodes[0]);
    let (id, _, first) = nodes[0]
        .mls
        .create_group(&nodes[1].mls.key_package().unwrap(), &cred(&nodes[1]))
        .unwrap();
    nodes[1].mls.join(&welcome(&first), &creator).unwrap();
    if nodes.len() > 2 {
        let kps: Vec<Vec<u8>> = nodes[2..]
            .iter()
            .map(|n| n.mls.key_package().unwrap())
            .collect();
        let (commit, rest) = nodes[0].mls.add_any(&id, &kps).unwrap();
        assert_eq!(accept(&mut nodes[1], &commit), None);
        for n in &mut nodes[2..] {
            n.mls.join(&welcome(&rest), &creator).unwrap();
        }
    }
    id
}

fn everyone(n: usize) -> Vec<usize> {
    (0..n).collect()
}

/// Все перечисленные шлют по сообщению, и каждый читает сообщения остальных.
fn all_to_all(nodes: &mut [Node], id: &GroupId, who: &[usize], tag: &str) {
    let wires: Vec<(usize, Vec<u8>)> = who
        .iter()
        .map(|&i| (i, text(&mut nodes[i], id, &format!("{tag} {i}"))))
        .collect();
    for (from, wire) in &wires {
        for &to in who {
            let expected = (to != *from).then(|| format!("{tag} {from}"));
            assert_eq!(
                accept(&mut nodes[to], wire),
                expected,
                "участник {to}, сообщение от {from}"
            );
        }
    }
}

/// Эпоха, одинаковая у всех перечисленных.
fn same_epoch(nodes: &mut [Node], id: &GroupId, who: &[usize]) -> u64 {
    let first = nodes[who[0]].mls.epoch(id).unwrap();
    for &i in who {
        assert_eq!(
            nodes[i].mls.epoch(id).unwrap(),
            first,
            "участник {i} в другой эпохе"
        );
    }
    first
}

/// Снимок дерева, одинаковый у всех перечисленных.
fn same_roster(nodes: &mut [Node], id: &GroupId, who: &[usize]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let first = nodes[who[0]].mls.roster(id).unwrap();
    for &i in who {
        assert_eq!(
            nodes[i].mls.roster(id).unwrap(),
            first,
            "дерево у участника {i} разошлось"
        );
    }
    first
}

/// 2, 3 и 10 участников: все читают всех; после перезапуска (группы и ключи
/// читаются из базы) — тоже.
#[test]
fn groups_of_2_3_and_10_members_survive_restart() {
    for n in [2, 3, 10] {
        let mut nodes = nodes(&format!("group{n}"), n);
        let who = everyone(n);
        let id = group(&mut nodes);
        assert_eq!(same_roster(&mut nodes, &id, &who).len(), n);
        all_to_all(&mut nodes, &id, &who, "привет");
        let epoch = same_epoch(&mut nodes, &id, &who);

        for node in &mut nodes {
            node.mls = reopen(&node.dir);
        }
        assert_eq!(same_epoch(&mut nodes, &id, &who), epoch);
        all_to_all(&mut nodes, &id, &who, "после перезапуска");
    }
}

/// Добавление в середине, удаление (исключённый больше никого не читает, и его
/// не читают) и повторный вход по свежему KeyPackage. Устройство аккаунта — тоже
/// лист, так что это же и есть «добавить/убрать устройство».
#[test]
fn member_added_removed_and_rejoins() {
    let mut nodes = nodes("members", 4);
    let id = group(&mut nodes[..3]);
    all_to_all(&mut nodes, &id, &[0, 1, 2], "втроём");

    // Новый участник: коммит видят все, Welcome — только он.
    let kp = nodes[3].mls.key_package().unwrap();
    let (commit, fresh) = nodes[0].mls.add_any(&id, &[kp]).unwrap();
    assert_eq!(accept(&mut nodes[1], &commit), None);
    assert_eq!(accept(&mut nodes[2], &commit), None);
    let creator = cred(&nodes[0]);
    nodes[3].mls.join(&welcome(&fresh), &creator).unwrap();
    assert_eq!(same_roster(&mut nodes, &id, &everyone(4)).len(), 4);
    all_to_all(&mut nodes, &id, &everyone(4), "вчетвером");

    // Участника 1 исключили: коммит доходит до остальных, он его не видит.
    let outcast = nodes[1].mls.aid.clone();
    let commit = nodes[0].mls.remove(&id, &outcast).unwrap();
    assert_eq!(accept(&mut nodes[2], &commit), None);
    assert_eq!(accept(&mut nodes[3], &commit), None);
    assert_eq!(same_roster(&mut nodes, &id, &[0, 2, 3]).len(), 3);
    all_to_all(&mut nodes, &id, &[0, 2, 3], "без него");
    let new = text(&mut nodes[2], &id, "новое");
    assert!(nodes[1].mls.decrypt(&new).is_err(), "исключённый читает");
    let old = text(&mut nodes[1], &id, "из прошлой эпохи");
    for to in [0, 2, 3] {
        assert!(
            nodes[to].mls.decrypt(&old).is_err(),
            "участник {to} принял сообщение исключённого"
        );
    }

    // Повторный вход: свежий KeyPackage, Welcome — снова в обмене.
    let kp = nodes[1].mls.key_package().unwrap();
    let (commit, fresh) = nodes[0].mls.add_any(&id, &[kp]).unwrap();
    assert_eq!(accept(&mut nodes[2], &commit), None);
    assert_eq!(accept(&mut nodes[3], &commit), None);
    let creator = cred(&nodes[0]);
    nodes[1].mls.join(&welcome(&fresh), &creator).unwrap();
    assert_eq!(same_roster(&mut nodes, &id, &everyone(4)).len(), 4);
    all_to_all(&mut nodes, &id, &everyone(4), "снова");
}

/// Обновление ключа одним участником принимают все; два предложения в одной
/// эпохе выполняются одним коммитом третьего — поддержанное MLS правило для
/// одновременных изменений.
#[test]
fn key_update_and_concurrent_proposals_land_in_one_commit() {
    let mut nodes = nodes("update", 3);
    let who = everyone(3);
    let id = group(&mut nodes);
    let before = same_roster(&mut nodes, &id, &who);
    let epoch = same_epoch(&mut nodes, &id, &who);

    let commit = nodes[2].mls.self_update(&id).unwrap();
    assert_eq!(accept(&mut nodes[0], &commit), None);
    assert_eq!(accept(&mut nodes[1], &commit), None);
    assert_ne!(same_roster(&mut nodes, &id, &who), before);
    assert_eq!(same_epoch(&mut nodes, &id, &who), epoch + 1);
    all_to_all(&mut nodes, &id, &who, "после обновления");

    let before = same_roster(&mut nodes, &id, &who);
    let epoch = same_epoch(&mut nodes, &id, &who);
    let p0 = nodes[0].mls.propose_update(&id).unwrap();
    let p1 = nodes[1].mls.propose_update(&id).unwrap();
    assert_eq!(accept(&mut nodes[1], &p0), None);
    assert_eq!(accept(&mut nodes[2], &p0), None);
    assert_eq!(accept(&mut nodes[0], &p1), None);
    assert_eq!(accept(&mut nodes[2], &p1), None);
    assert_eq!(
        same_epoch(&mut nodes, &id, &who),
        epoch,
        "предложение не меняет эпоху"
    );

    let commit = nodes[2].mls.self_update(&id).unwrap();
    assert_eq!(accept(&mut nodes[0], &commit), None);
    assert_eq!(accept(&mut nodes[1], &commit), None);
    let after = same_roster(&mut nodes, &id, &who);
    assert_eq!(same_epoch(&mut nodes, &id, &who), epoch + 1);
    for leaf in 0..3 {
        assert_ne!(after[leaf].1, before[leaf].1, "лист {leaf} не обновился");
    }
    all_to_all(&mut nodes, &id, &who, "после предложений");
}

/// Два коммита в одной эпохи (fork) OpenMLS не примиряет — по baseline §8 не
/// угадываем: чужие коммиты и сообщения отклоняются, состояние не портится,
/// выход — новая группа (рукопожатие заново).
#[test]
fn concurrent_commits_fail_closed_and_new_group_recovers() {
    let mut nodes = nodes("fork", 2);
    let id = group(&mut nodes);
    let c0 = nodes[0].mls.self_update(&id).unwrap();
    let c1 = nodes[1].mls.self_update(&id).unwrap();
    assert!(
        nodes[0].mls.decrypt(&c1).is_err(),
        "чужой коммит из прошлой эпохи принят"
    );
    assert!(nodes[1].mls.decrypt(&c0).is_err());
    assert!(
        nodes[1].mls.decrypt(&c1).is_err(),
        "свой коммит повторно принят"
    );

    // Ни одно сообщение больше не читается ни в одну сторону; повторы и битые
    // кадры — ошибка, не паника и не порча состояния.
    let (m0, m1) = (text(&mut nodes[0], &id, "0"), text(&mut nodes[1], &id, "1"));
    assert!(nodes[1].mls.decrypt(&m0).is_err());
    assert!(nodes[0].mls.decrypt(&m1).is_err());
    let mut broken = m0.clone();
    *broken.last_mut().unwrap() ^= 1;
    assert!(nodes[1].mls.decrypt(&broken).is_err());

    // Новое рукопожатие: новая группа работает, старая остаётся закрытой.
    let (kp1, peer, creator) = (
        nodes[1].mls.key_package().unwrap(),
        cred(&nodes[1]),
        cred(&nodes[0]),
    );
    let (fresh, _, wire) = nodes[0].mls.create_group(&kp1, &peer).unwrap();
    assert_ne!(fresh, id);
    nodes[1].mls.join(&welcome(&wire), &creator).unwrap();
    let hello = text(&mut nodes[0], &fresh, "в новой");
    assert_eq!(accept(&mut nodes[1], &hello), Some("в новой".into()));
    let answer = text(&mut nodes[1], &fresh, "ответ");
    assert_eq!(accept(&mut nodes[0], &answer), Some("ответ".into()));
    let stranded = text(&mut nodes[0], &id, "в старую");
    assert!(nodes[1].mls.decrypt(&stranded).is_err());
}

/// Устаревшая эпоха: пропустивший коммит не читает новых сообщений, его
/// сообщения не читают другие, неудачи ничего не портят; когда опоздавший
/// коммит доходит — догоняет. Секреты прошлых эпох не хранятся (заводская
/// политика OpenMLS): сообщение, отправленное до коммита и доставленное после,
/// не читается — отправитель повторит его новым шифротекстом.
#[test]
fn stale_member_refused_until_missed_commit_arrives() {
    let mut nodes = nodes("stale", 3);
    let who = everyone(3);
    let id = group(&mut nodes);
    let epoch = same_epoch(&mut nodes, &id, &who);

    // Участник 2 пропустил коммит.
    let commit = nodes[0].mls.self_update(&id).unwrap();
    assert_eq!(accept(&mut nodes[1], &commit), None);
    let old = text(&mut nodes[2], &id, "из прошлой эпохи");
    assert!(nodes[0].mls.decrypt(&old).is_err());
    assert!(nodes[1].mls.decrypt(&old).is_err());
    let new = text(&mut nodes[1], &id, "из новой");
    assert!(nodes[2].mls.decrypt(&new).is_err());
    assert_eq!(
        nodes[2].mls.epoch(&id).unwrap(),
        epoch,
        "неудачи не двигают эпоху"
    );

    // Опоздавший коммит доходит — догнал; и сообщение новой эпохи, пришедшее
    // раньше коммита, теперь читается.
    assert_eq!(accept(&mut nodes[2], &commit), None);
    assert_eq!(same_epoch(&mut nodes, &id, &who), epoch + 1);
    assert_eq!(accept(&mut nodes[2], &new), Some("из новой".into()));
    all_to_all(&mut nodes, &id, &who, "догнал");

    // Отправлено до следующего коммита, доставлено после — не читается.
    let stranded = text(&mut nodes[0], &id, "застряло в пути");
    let commit = nodes[1].mls.self_update(&id).unwrap();
    assert_eq!(accept(&mut nodes[0], &commit), None);
    assert_eq!(accept(&mut nodes[2], &commit), None);
    assert_eq!(same_epoch(&mut nodes, &id, &who), epoch + 2);
    assert!(
        nodes[2].mls.decrypt(&stranded).is_err(),
        "сообщение прошлой эпохи прочитано"
    );
    all_to_all(&mut nodes, &id, &who, "в новой эпохе");

    // Тот же кадр дважды — вторая копия отклоняется, следующие читаются.
    let twice = text(&mut nodes[0], &id, "дважды");
    assert_eq!(accept(&mut nodes[1], &twice), Some("дважды".into()));
    assert!(nodes[1].mls.decrypt(&twice).is_err(), "повтор расшифрован");
    let then = text(&mut nodes[0], &id, "затем");
    assert_eq!(accept(&mut nodes[1], &then), Some("затем".into()));
}

/// Группа сразу с двумя: та же база после MLS принимает транзакцию хранилища.
#[test]
fn create_with_two_then_transaction() {
    let mut ns = nodes("cw", 3);
    let members = vec![
        (ns[1].mls.key_package().unwrap(), cred(&ns[1])),
        (ns[2].mls.key_package().unwrap(), cred(&ns[2])),
    ];
    let (id, w) = ns[0].mls.create_with(&members).unwrap();
    let creator = cred(&ns[0]);
    for n in &mut ns[1..] {
        n.mls.join(&welcome(&w), &creator).unwrap();
    }
    assert_eq!(ns[0].mls.aids(&id).unwrap().len(), 3);
    eprintln!("DBG before tx");
    ns[0]
        .conn
        .unchecked_transaction()
        .unwrap()
        .commit()
        .unwrap();
    eprintln!("DBG after tx");
}
