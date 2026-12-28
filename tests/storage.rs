use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use roselet_sync::access::{Access, DEFAULT_SPACE as MINE, Error, split_name};
use roselet_sync::store::{KEPT, MAX_SIZE, PutError, Store};

fn temp_dir() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("roselet-sync-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    roselet_sync::create_dir(&dir).unwrap();
    dir
}

/// Stockage avec un espace prêt, comme après `roselet-sync add pc`.
fn open(dir: &Path) -> Store {
    match Access::new(dir).create_space(MINE) {
        Ok(()) | Err(Error::SpaceExists) => Store::open(dir).unwrap(),
        Err(e) => panic!("{e}"),
    }
}

fn versions_dir(dir: &Path) -> PathBuf {
    dir.join("spaces").join(MINE).join("versions")
}

fn age(text: &str) -> Vec<u8> {
    format!("age-encryption.org/v1\n{text}").into_bytes()
}

#[test]
fn versions_follow_each_other_and_old_ones_go() {
    let dir = temp_dir();
    let store = open(&dir);
    assert_eq!(store.current(MINE).unwrap(), 0);
    assert!(store.get(MINE, None).unwrap().is_none());
    for n in 0..25 {
        assert_eq!(
            store.put(MINE, "pc", n, &age(&n.to_string())).unwrap(),
            n + 1
        );
    }
    let versions = store.versions(MINE).unwrap();
    assert_eq!(versions.len(), KEPT);
    assert_eq!((versions[0].version, versions[KEPT - 1].version), (25, 6));
    assert_eq!(store.get(MINE, None).unwrap().unwrap(), (25, age("24")));
    assert_eq!(store.get(MINE, Some(6)).unwrap().unwrap().1, age("5"));
    assert!(store.get(MINE, Some(5)).unwrap().is_none());

    // Parti d'une version dépassée, ou qui n'existe pas encore.
    for base in [0, 24, 26] {
        let refused = store.put(MINE, "pc", base, &age("x"));
        assert!(matches!(refused, Err(PutError::Conflict(25))));
    }
    drop(store);
    // Un morceau laissé par une coupure et un fichier étranger ne comptent pas.
    let versions = versions_dir(&dir);
    std::fs::write(versions.join(format!("{:020}_pc.age.tmp", 26)), "x").unwrap();
    std::fs::write(versions.join("99_pc.age"), "x").unwrap();
    let store = open(&dir);
    assert_eq!(store.current(MINE).unwrap(), 25);
    assert_eq!(store.put(MINE, "pc", 25, &age("suite")).unwrap(), 26);
    assert_eq!(store.get(MINE, None).unwrap().unwrap(), (26, age("suite")));
}

#[test]
fn readable_or_huge_content_is_never_written() {
    let dir = temp_dir();
    let store = open(&dir);
    for bytes in [&b"[[hosts]]\nname = \"web\""[..], b""] {
        let refused = store.put(MINE, "pc", 0, bytes);
        assert!(matches!(refused, Err(PutError::NotEncrypted)));
    }
    let huge = age(&"x".repeat(MAX_SIZE));
    assert!(matches!(
        store.put(MINE, "pc", 0, &huge),
        Err(PutError::TooBig)
    ));
    assert_eq!(std::fs::read_dir(versions_dir(&dir)).unwrap().count(), 0);
}

#[test]
fn only_one_of_two_simultaneous_uploads_wins() {
    let dir = temp_dir();
    let store = open(&dir);
    for base in 0..10 {
        let wins = std::thread::scope(|scope| {
            let store = &store;
            let uploads = ["a", "b", "c", "d"]
                .map(|name| scope.spawn(move || store.put(MINE, name, base, &age(name)).is_ok()));
            uploads.map(|upload| upload.join().unwrap())
        });
        assert_eq!(wins.iter().filter(|won| **won).count(), 1);
        assert_eq!(store.current(MINE).unwrap(), base + 1);
    }
}

#[test]
fn a_second_server_on_the_same_folder_is_refused() {
    let dir = temp_dir();
    let first = Store::open(&dir).unwrap();
    assert!(Store::open(&dir).is_err());
    assert_eq!(Store::read_only(&dir).current(MINE).unwrap(), 0);
    drop(first);
    assert!(Store::open(&dir).is_ok());
}

#[test]
fn tokens_are_shown_once_and_revoked_one_by_one() {
    let dir = temp_dir();
    let access = Access::new(&dir);
    let pc = access.add(MINE, "PC-Bureau").unwrap();
    let phone = access.add(MINE, "portable").unwrap();
    assert_ne!(pc, phone);
    assert_eq!(pc.len(), "roselet_".len() + 64);
    for file in std::fs::read_dir(dir.join("tokens")).unwrap() {
        let path = file.unwrap().path();
        let written = format!("{path:?} {}", std::fs::read_to_string(&path).unwrap());
        assert!(!written.contains(&pc["roselet_".len()..]));
    }

    let found = access.find(&pc).unwrap().unwrap();
    assert_eq!(
        (found.space.as_str(), found.name.as_str()),
        (MINE, "PC-Bureau")
    );
    let almost = format!("{}x", &pc[..pc.len() - 1]);
    for wrong in ["", "roselet_", "roselet_../access", &pc[8..], &almost] {
        assert!(access.find(wrong).unwrap().is_none(), "{wrong}");
    }
    let again = access.add(MINE, "pc-bureau");
    assert!(matches!(again, Err(Error::MachineExists)));
    let long = "a".repeat(65);
    for bad in ["", "..", "../x", "a b", "a/b", ".caché", "é", "a\nb", &long] {
        assert!(matches!(access.add(MINE, bad), Err(Error::Name)), "{bad}");
        assert!(matches!(access.add(bad, "pc"), Err(Error::Name)), "{bad}");
        assert!(matches!(access.create_space(bad), Err(Error::Name)));
    }
    access.revoke(MINE, "PC-Bureau").unwrap();
    assert!(access.find(&pc).unwrap().is_none());
    assert!(access.find(&phone).unwrap().is_some());
    let twice = access.revoke(MINE, "PC-Bureau");
    assert!(matches!(twice, Err(Error::NoMachine)));
    // Même nom, nouveau jeton : l'ancien reste refusé.
    let again = access.add(MINE, "PC-Bureau").unwrap();
    assert!(access.find(&pc).unwrap().is_none());
    assert!(access.find(&again).unwrap().is_some());
}

#[test]
fn simultaneous_commands_lose_no_machine() {
    let dir = temp_dir();
    std::thread::scope(|scope| {
        for n in 0..8 {
            let dir = &dir;
            scope.spawn(move || Access::new(dir).add(MINE, &format!("m{n}")).unwrap());
        }
    });
    assert_eq!(Access::new(&dir).machines().unwrap().len(), 8);
}

#[test]
fn spaces_do_not_touch_each_other() {
    let dir = temp_dir();
    let access = Access::new(&dir);
    assert_eq!(split_name("pc"), (MINE, "pc"));
    assert_eq!(split_name("alice/pc"), ("alice", "pc"));
    // Une faute de frappe n'ouvre pas un espace vide.
    assert!(matches!(access.add("alise", "pc"), Err(Error::NoSpace)));
    access.create_space("alice").unwrap();
    access.create_space("bob").unwrap();
    let same = access.create_space("Alice");
    assert!(matches!(same, Err(Error::SpaceExists)));
    let alice = access.add("alice", "pc").unwrap();
    let bob = access.add("bob", "pc").unwrap();

    let store = Store::open(&dir).unwrap();
    assert_eq!(store.put("alice", "pc", 0, &age("a1")).unwrap(), 1);
    assert_eq!(store.put("alice", "pc", 1, &age("a2")).unwrap(), 2);
    assert_eq!(store.put("bob", "pc", 0, &age("b1")).unwrap(), 1);
    assert_eq!(store.get("alice", None).unwrap().unwrap().1, age("a2"));
    assert_eq!(store.get("bob", None).unwrap().unwrap(), (1, age("b1")));
    assert!(store.get("bob", Some(2)).unwrap().is_none());

    access.delete_space("alice").unwrap();
    assert!(access.find(&alice).unwrap().is_none());
    assert!(matches!(access.delete_space("alice"), Err(Error::NoSpace)));
    // Un envoi commencé avant la suppression ne fait pas revenir l'espace.
    assert!(store.put("alice", "pc", 0, &age("x")).is_err());
    assert_eq!(access.spaces().unwrap(), ["bob"]);
    assert_eq!(access.find(&bob).unwrap().unwrap().space, "bob");
    assert_eq!(store.get("bob", None).unwrap().unwrap().1, age("b1"));
}

#[test]
fn a_damaged_token_file_blocks_only_its_machine() {
    let dir = temp_dir();
    let access = Access::new(&dir);
    let pc = access.add(MINE, "pc").unwrap();
    let file = std::fs::read_dir(dir.join("tokens")).unwrap().next();
    std::fs::write(file.unwrap().unwrap().path(), "{").unwrap();
    assert!(matches!(access.find(&pc), Err(Error::Damaged(..))));
    let listed = access.add(MINE, "autre");
    assert!(
        matches!(listed, Err(Error::Damaged(..))),
        "signalé, pas ignoré"
    );
}

#[cfg(unix)]
#[test]
fn everything_is_private_to_the_owner() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_dir();
    let dir = root.join("data");
    roselet_sync::create_dir(&dir).unwrap();
    Access::new(&dir).add(MINE, "pc").unwrap();
    let store = open(&dir);
    store.put(MINE, "pc", 0, &age("x")).unwrap();
    let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dir.clone()), 0o700);
    for folder in [versions_dir(&dir), dir.join("tokens")] {
        assert_eq!(mode(folder.clone()), 0o700);
        let file = std::fs::read_dir(folder).unwrap().next();
        assert_eq!(mode(file.unwrap().unwrap().path()), 0o600);
    }
}
