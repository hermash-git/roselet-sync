//! Le vrai programme, lancé et interrogé par de vraies connexions.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PROGRAM: &str = env!("CARGO_BIN_EXE_roselet-sync");

struct Server {
    child: Child,
    address: String,
    data: PathBuf,
    log: Arc<Mutex<String>>,
}

struct Answer {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Answer {
    fn version(&self) -> Option<u64> {
        self.head
            .lines()
            .find_map(|l| l.strip_prefix("roselet-version: "))
            .map(|v| v.trim().parse().unwrap())
    }
}

fn command(data: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(PROGRAM);
    command.args(args).env("ROSELET_SYNC_DATA", data);
    command.output().unwrap()
}

impl Server {
    fn start(name: &str) -> Self {
        let data = std::env::temp_dir().join(format!("roselet-sync-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        Self::on(data)
    }

    fn on(data: PathBuf) -> Self {
        let mut child = Command::new(PROGRAM)
            .arg("serve")
            .env("ROSELET_SYNC_DATA", &data)
            .env("ROSELET_SYNC_LISTEN", "127.0.0.1:0")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let log = Arc::new(Mutex::new(String::new()));
        let address = loop {
            let line = lines.next().expect("le serveur s'est arrêté").unwrap();
            if let Some(rest) = line.strip_prefix("Listening on http://") {
                break rest.split(',').next().unwrap().to_owned();
            }
        };
        let kept = Arc::clone(&log);
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                let mut log = kept.lock().unwrap();
                log.push_str(&line);
                log.push('\n');
            }
        });
        Self {
            child,
            address,
            data,
            log,
        }
    }

    fn add(&self, name: &str) -> String {
        let output = command(&self.data, &["add", name]);
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn send(&self, head: &str, body: &[u8]) -> Answer {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let head = format!("{head}\r\nHost: test\r\nConnection: close\r\n\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        // Le serveur peut répondre et fermer sans tout lire.
        let _ = stream.write_all(body);
        let mut bytes = Vec::new();
        let mut part = [0; 65536];
        while let Ok(read @ 1..) = stream.read(&mut part) {
            bytes.extend_from_slice(&part[..read]);
        }
        let end = bytes.windows(4).position(|w| w == b"\r\n\r\n");
        let end = end.expect("réponse sans en-têtes");
        let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
        Answer {
            status: head.split(' ').nth(1).unwrap().parse().unwrap(),
            head,
            body: bytes[end + 4..].to_vec(),
        }
    }

    fn get(&self, path: &str, token: &str) -> Answer {
        self.send(
            &format!("GET {path} HTTP/1.1\r\nAuthorization: Bearer {token}"),
            b"",
        )
    }

    fn put(&self, token: &str, base: u64, body: &[u8]) -> Answer {
        let size = body.len();
        self.send(
            &format!(
                "PUT /v1/data HTTP/1.1\r\nAuthorization: Bearer {token}\r\nroselet-base: {base}\r\nContent-Length: {size}"
            ),
            body,
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn age(text: &str) -> Vec<u8> {
    format!("age-encryption.org/v1\n{text}").into_bytes()
}

#[test]
fn two_machines_share_one_file_without_overwriting_each_other() {
    let server = Server::start("share");
    // Machines ajoutées pendant que le serveur tourne.
    let (pc, laptop) = (server.add("pc"), server.add("portable"));
    let empty = server.get("/v1/data", &pc);
    assert_eq!((empty.status, empty.version()), (204, Some(0)));

    let sent = server.put(&pc, 0, &age("un"));
    assert_eq!((sent.status, sent.version()), (204, Some(1)));
    // Le portable partait lui aussi de rien : refusé, avec le numéro à aller chercher.
    let late = server.put(&laptop, 0, &age("deux"));
    assert_eq!((late.status, late.version()), (409, Some(1)));
    let read = server.get("/v1/data", &laptop);
    assert_eq!((read.status, read.version()), (200, Some(1)));
    assert_eq!(read.body, age("un"));
    assert!(read.head.contains("cache-control: no-store"));
    assert_eq!(server.put(&laptop, 1, &age("fusion")).version(), Some(2));

    assert_eq!(server.get("/v1/data", &pc).body, age("fusion"));
    assert_eq!(server.get("/v1/data/1", &pc).body, age("un"));
    for path in ["/v1/data/3", "/v1/data/x", "/v1/data/-1", "/autre"] {
        assert_eq!(server.get(path, &pc).status, 404, "{path}");
    }
    let list = String::from_utf8(server.get("/v1/versions", &pc).body).unwrap();
    assert!(list.starts_with("[{\"version\":2,\"machine\":\"portable\",\"size\":28,\"at\":"));

    let log = server.log.lock().unwrap().clone();
    assert!(
        log.contains("version 2 from default/portable (28 bytes)"),
        "{log}"
    );
    assert!(
        !log.contains("roselet_") && !log.contains("fusion"),
        "{log}"
    );
}

#[test]
fn a_revoked_or_unknown_machine_gets_nothing() {
    let server = Server::start("revoke");
    let (pc, lost) = (server.add("pc"), server.add("perdu"));
    assert_eq!(server.put(&pc, 0, &age("un")).status, 204);
    assert_eq!(server.get("/v1/data", &lost).status, 200);
    assert!(command(&server.data, &["revoke", "perdu"]).status.success());

    for path in ["/v1/data", "/v1/data/1", "/v1/versions", "/autre"] {
        for token in [lost.as_str(), "", "roselet_00"] {
            let refused = server.get(path, token);
            assert_eq!(refused.status, 401, "{path}");
            assert_eq!(refused.version(), None);
        }
    }
    assert_eq!(server.put(&lost, 1, &age("x")).status, 401);
    let none = server.send("GET /v1/data HTTP/1.1", b"");
    assert_eq!(none.status, 401);
    assert_eq!(server.send("GET /v1/health HTTP/1.1", b"").body, b"ok\n");
    let read = server.get("/v1/data", &pc);
    assert_eq!((read.version(), read.body), (Some(1), age("un")));
}

#[test]
fn people_on_the_same_server_never_see_each_other() {
    let server = Server::start("spaces");
    assert!(!command(&server.data, &["add", "alice/pc"]).status.success());
    for space in ["alice", "bob"] {
        assert!(command(&server.data, &["create", space]).status.success());
    }
    let (alice, bob) = (server.add("alice/pc"), server.add("bob/pc"));
    assert_eq!(server.put(&alice, 0, &age("a1")).version(), Some(1));
    assert_eq!(server.put(&alice, 1, &age("a2")).version(), Some(2));
    // Pour Bob, tout est comme s'il était seul.
    assert_eq!(server.get("/v1/data", &bob).version(), Some(0));
    assert_eq!(server.get("/v1/versions", &bob).body, b"[]");
    for path in [
        "/v1/data/1",
        "/v1/data/2",
        "/v1/data/alice",
        "/v1/data/..%2Falice",
    ] {
        assert_eq!(server.get(path, &bob).status, 404, "{path}");
    }
    assert_eq!(server.put(&bob, 0, &age("b1")).version(), Some(1));
    assert_eq!(server.get("/v1/data", &alice).body, age("a2"));

    // Alice prend toutes ses places avec des envois qui n'en finissent pas.
    let slow: Vec<TcpStream> = (0..6)
        .map(|_| {
            let mut stream = TcpStream::connect(&server.address).unwrap();
            let head = format!(
                "PUT /v1/data HTTP/1.1\r\nHost: t\r\nAuthorization: Bearer {alice}\r\nroselet-base: 2\r\nContent-Length: 1000\r\n\r\nage"
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream
        })
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    assert_eq!(server.put(&bob, 1, &age("b2")).version(), Some(2));
    // Une place attendue le serait 10 s (`BUSY_WAIT`).
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(slow);

    let refused = command(&server.data, &["delete", "alice"]);
    assert!(!refused.status.success());
    assert_eq!(server.get("/v1/data", &alice).status, 200);
    let shown = command(&server.data, &["spaces"]).stdout;
    let shown = String::from_utf8(shown).unwrap();
    assert!(
        shown.starts_with("alice\t1 machines\tlast upload 20"),
        "{shown}"
    );
    let deleted = command(&server.data, &["delete", "alice", "--yes"]);
    assert!(deleted.status.success());
    assert_eq!(server.get("/v1/data", &alice).status, 401);
    assert_eq!(server.get("/v1/data", &bob).body, age("b2"));
}

/// Un robot qui essaie des jetons ne bloque pas une machine autorisée.
#[test]
fn many_wrong_tokens_do_not_lock_a_machine_out() {
    let server = Server::start("robot");
    let pc = server.add("pc");
    std::thread::scope(|scope| {
        let robots: Vec<_> = (0..40)
            .map(|_| scope.spawn(|| server.get("/v1/data", "roselet_00").status))
            .collect();
        std::thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        assert_eq!(server.put(&pc, 0, &age("un")).status, 204);
        // Large : seule compte la réponse, pas la vitesse de la machine de test.
        assert!(started.elapsed() < Duration::from_secs(5));
        let answers: Vec<u16> = robots.into_iter().map(|r| r.join().unwrap()).collect();
        assert!(answers.iter().all(|s| matches!(s, 401 | 429)));
        assert!(answers.contains(&429));
    });
    let log = server.log.lock().unwrap();
    assert_eq!(log.matches("refused").count(), 1, "{log}");
}

#[test]
fn bad_uploads_change_nothing() {
    let server = Server::start("bad");
    let pc = server.add("pc");
    assert_eq!(server.put(&pc, 0, b"[[hosts]]").status, 422);
    let head = format!("PUT /v1/data HTTP/1.1\r\nAuthorization: Bearer {pc}");
    let no_base = server.send(&format!("{head}\r\nContent-Length: 0"), b"");
    assert_eq!(no_base.status, 428);
    // Trop gros : annoncé, puis sans l'annoncer.
    let huge = server.send(
        &format!("{head}\r\nroselet-base: 0\r\nContent-Length: 99999999"),
        b"",
    );
    assert_eq!(huge.status, 413);
    let mut body = format!("{:x}\r\n", 17 * 1024 * 1024).into_bytes();
    body.resize(body.len() + 17 * 1024 * 1024, b'x');
    body.extend_from_slice(b"\r\n0\r\n\r\n");
    let huge = server.send(
        &format!("{head}\r\nroselet-base: 0\r\nTransfer-Encoding: chunked"),
        &body,
    );
    assert_eq!(huge.status, 413);
    // Envoi coupé au milieu.
    {
        let mut stream = TcpStream::connect(&server.address).unwrap();
        let cut = format!("{head}\r\nHost: t\r\nroselet-base: 0\r\nContent-Length: 1000\r\n\r\n");
        stream.write_all(cut.as_bytes()).unwrap();
        stream.write_all(&age("moitié")).unwrap();
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(server.get("/v1/data", &pc).version(), Some(0));

    // Le plus gros contenu permis passe, entier.
    let mut full = age("");
    full.resize(16 * 1024 * 1024, b'z');
    assert_eq!(server.put(&pc, 0, &full).version(), Some(1));
    assert!(server.get("/v1/data", &pc).body == full);
}

#[test]
fn a_restart_keeps_everything_and_a_stop_is_clean() {
    let mut server = Server::start("restart");
    let pc = server.add("pc");
    assert_eq!(server.put(&pc, 0, &age("un")).status, 204);
    let second = Command::new(PROGRAM)
        .arg("serve")
        .env("ROSELET_SYNC_DATA", &server.data)
        .env("ROSELET_SYNC_LISTEN", "127.0.0.1:0")
        .output()
        .unwrap();
    assert!(!second.status.success());
    let error = String::from_utf8_lossy(&second.stderr).into_owned();
    assert!(error.contains("another server"), "{error}");

    let health = Command::new(PROGRAM)
        .arg("health")
        .env("ROSELET_SYNC_LISTEN", &server.address)
        .output()
        .unwrap();
    assert!(health.status.success());

    #[cfg(unix)]
    {
        // Comme `docker stop`, avec une demande commencée et jamais finie.
        let mut open = TcpStream::connect(&server.address).unwrap();
        open.write_all(b"GET /v1/da").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let kill = format!("kill {}", server.child.id());
        let started = Instant::now();
        let sent = Command::new("sh").args(["-c", &kill]).status().unwrap();
        assert!(sent.success());
        assert!(server.child.wait().unwrap().success());
        assert!(started.elapsed() < Duration::from_secs(9));
    }
    #[cfg(not(unix))]
    server.child.kill().unwrap();
    let _ = server.child.wait();

    let data = server.data.with_extension("suite");
    let _ = std::fs::remove_dir_all(&data);
    std::fs::rename(&server.data, &data).unwrap();
    let server = Server::on(data);
    let read = server.get("/v1/data", &pc);
    assert_eq!((read.version(), read.body), (Some(1), age("un")));
    let shown = command(&server.data, &["versions"]).stdout;
    assert!(String::from_utf8(shown).unwrap().starts_with("1\t20"));
    let shown = command(&server.data, &["machines"]).stdout;
    assert!(
        String::from_utf8(shown)
            .unwrap()
            .starts_with("default/pc\tadded 20")
    );
}
