use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use roselet_sync::machines::{Error, Machines};
use roselet_sync::store::{KEPT, MAX_SIZE, PutError, Store};

fn temp_dir() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("roselet-sync-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    roselet_sync::create_dir(&dir).unwrap();
    dir
}

fn age(text: &str) -> Vec<u8> {
    format!("age-encryption.org/v1\n{text}").into_bytes()
}

#[test]
fn versions_follow_each_other_and_old_ones_go() {
    let dir = temp_dir();
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.current().unwrap(), 0);
    assert!(store.get(None).unwrap().is_none());
    for n in 0..25 {
        assert_eq!(store.put(n, "pc", &age(&n.to_string())).unwrap(), n + 1);
    }
    let versions = store.versions().unwrap();
    assert_eq!(versions.len(), KEPT);
    assert_eq!((versions[0].version, versions[KEPT - 1].version), (25, 6));
    assert_eq!(store.get(None).unwrap().unwrap(), (25, age("24")));
    assert_eq!(store.get(Some(6)).unwrap().unwrap().1, age("5"));
    assert!(store.get(Some(5)).unwrap().is_none());

    // Parti d'une version dépassée, ou qui n'existe pas encore.
    for base in [0, 24, 26] {
        let refused = store.put(base, "pc", &age("x"));
        assert!(matches!(refused, Err(PutError::Conflict(25))));
    }
    drop(store);
    // Un morceau laissé par une coupure et un fichier étranger ne comptent pas.
    let versions = dir.join("versions");
    std::fs::write(versions.join(format!("{:020}_pc.age.tmp", 26)), "x").unwrap();
    std::fs::write(versions.join("99_pc.age"), "x").unwrap();
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.current().unwrap(), 25);
    assert_eq!(store.put(25, "pc", &age("suite")).unwrap(), 26);
    assert_eq!(store.get(None).unwrap().unwrap(), (26, age("suite")));
}

#[test]
fn readable_or_huge_content_is_never_written() {
    let dir = temp_dir();
    let store = Store::open(&dir).unwrap();
    for bytes in [&b"[[hosts]]\nname = \"web\""[..], b""] {
        let refused = store.put(0, "pc", bytes);
        assert!(matches!(refused, Err(PutError::NotEncrypted)));
    }
    let huge = age(&"x".repeat(MAX_SIZE));
    assert!(matches!(store.put(0, "pc", &huge), Err(PutError::TooBig)));
    assert_eq!(std::fs::read_dir(dir.join("versions")).unwrap().count(), 0);
}

#[test]
fn only_one_of_two_simultaneous_uploads_wins() {
    let dir = temp_dir();
    let store = Store::open(&dir).unwrap();
    for base in 0..10 {
        let wins = std::thread::scope(|scope| {
            let store = &store;
            let uploads = ["a", "b", "c", "d"]
                .map(|name| scope.spawn(move || store.put(base, name, &age(name)).is_ok()));
            uploads.map(|upload| upload.join().unwrap())
        });
        assert_eq!(wins.iter().filter(|won| **won).count(), 1);
        assert_eq!(store.current().unwrap(), base + 1);
    }
}

#[test]
fn a_second_server_on_the_same_folder_is_refused() {
    let dir = temp_dir();
    let first = Store::open(&dir).unwrap();
    assert!(Store::open(&dir).is_err());
    assert_eq!(Store::read_only(&dir).current().unwrap(), 0);
    drop(first);
    assert!(Store::open(&dir).is_ok());
}

#[test]
fn tokens_are_shown_once_and_revoked_one_by_one() {
    let dir = temp_dir();
    let machines = Machines::new(&dir);
    let pc = machines.add("PC-Bureau").unwrap();
    let phone = machines.add("portable").unwrap();
    assert_ne!(pc, phone);
    assert_eq!(pc.len(), "roselet_".len() + 64);
    let file = std::fs::read_to_string(dir.join("machines.json")).unwrap();
    assert!(!file.contains(&pc) && !file.contains(&pc["roselet_".len()..]));

    assert_eq!(machines.find(&pc).unwrap().unwrap(), "PC-Bureau");
    let almost = format!("{}x", &pc[..pc.len() - 1]);
    for wrong in ["", "roselet_", &pc[8..], &almost] {
        assert!(machines.find(wrong).unwrap().is_none(), "{wrong}");
    }
    assert!(matches!(machines.add("pc-bureau"), Err(Error::Exists)));
    let long = "a".repeat(65);
    for bad in ["", "../x", "a b", "a/b", ".caché", "é", "a\nb", &long] {
        assert!(matches!(machines.add(bad), Err(Error::Name)), "{bad}");
    }
    machines.revoke("PC-Bureau").unwrap();
    assert!(machines.find(&pc).unwrap().is_none());
    assert!(machines.find(&phone).unwrap().is_some());
    assert!(matches!(machines.revoke("PC-Bureau"), Err(Error::Unknown)));
    // Même nom, nouveau jeton : l'ancien reste refusé.
    let again = machines.add("PC-Bureau").unwrap();
    assert!(machines.find(&pc).unwrap().is_none());
    assert!(machines.find(&again).unwrap().is_some());
}

#[test]
fn simultaneous_commands_lose_no_machine() {
    let dir = temp_dir();
    std::thread::scope(|scope| {
        for n in 0..8 {
            let dir = &dir;
            scope.spawn(move || Machines::new(dir).add(&format!("m{n}")).unwrap());
        }
    });
    assert_eq!(Machines::new(&dir).list().unwrap().len(), 8);
}

#[test]
fn a_damaged_list_is_never_rewritten() {
    let dir = temp_dir();
    let file = dir.join("machines.json");
    std::fs::write(&file, "{ \"machines\": [").unwrap();
    let machines = Machines::new(&dir);
    assert!(matches!(machines.add("pc"), Err(Error::Damaged(_))));
    assert!(matches!(machines.find("roselet_x"), Err(Error::Damaged(_))));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ \"machines\": [");
}

#[cfg(unix)]
#[test]
fn everything_is_private_to_the_owner() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_dir();
    let dir = root.join("data");
    roselet_sync::create_dir(&dir).unwrap();
    Machines::new(&dir).add("pc").unwrap();
    let store = Store::open(&dir).unwrap();
    store.put(0, "pc", &age("x")).unwrap();
    let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dir.clone()), 0o700);
    assert_eq!(mode(dir.join("versions")), 0o700);
    assert_eq!(mode(dir.join("machines.json")), 0o600);
    let version = std::fs::read_dir(dir.join("versions")).unwrap().next();
    assert_eq!(mode(version.unwrap().unwrap().path()), 0o600);
}
