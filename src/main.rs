use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use roselet_sync::access::{self, Access, DEFAULT_SPACE, split_name};
use roselet_sync::store::Store;
use roselet_sync::{create_dir, server};

const HELP: &str = "\
roselet-sync: keeps one encrypted Roselet file per person, without being able to read it

  roselet-sync serve               start the server
  roselet-sync add <machine>       allow a machine and show its token, once
  roselet-sync revoke <machine>    refuse a machine from now on
  roselet-sync machines            list the allowed machines
  roselet-sync versions [<space>]  list the kept versions
  roselet-sync health              check that the server answers

Several people on one server: one space each, unseen by the others.

  roselet-sync create <space>        make a space
  roselet-sync add <space>/<machine> allow a machine in this space (revoke: same form)
  roselet-sync spaces                list the spaces
  roselet-sync delete <space> --yes  delete a space, its file and its tokens

  ROSELET_SYNC_DATA    data folder (default: ./data)
  ROSELET_SYNC_LISTEN  address and port (default: 127.0.0.1:8470)

The server speaks plain HTTP: put it behind HTTPS (Tailscale Serve or a proxy).
";

/// Moins que les 10 s laissées par `docker stop`.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

type Failure = Box<dyn std::error::Error>;

fn data() -> PathBuf {
    std::env::var_os("ROSELET_SYNC_DATA").map_or_else(|| "data".into(), PathBuf::from)
}

fn listen() -> Result<SocketAddr, Failure> {
    let text = std::env::var("ROSELET_SYNC_LISTEN").unwrap_or_else(|_| "127.0.0.1:8470".into());
    text.parse()
        .map_err(|_| format!("ROSELET_SYNC_LISTEN: '{text}' is not an address and port").into())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["serve"] => serve(),
        ["add", name] => add(name),
        ["revoke", name] => {
            let (space, machine) = split_name(name);
            Access::new(&data())
                .revoke(space, machine)
                .map(|()| println!("{name} is refused from now on."))
                .map_err(Into::into)
        }
        ["create", space] => Access::new(&data())
            .create_space(space)
            .map(|()| println!("Space {space} is ready: roselet-sync add {space}/<machine>"))
            .map_err(Into::into),
        ["delete", space, "--yes"] => Access::new(&data())
            .delete_space(space)
            .map(|()| println!("Space {space} is deleted."))
            .map_err(Into::into),
        ["delete", space] => Err(format!(
            "this deletes the file of {space}, its {} kept versions and its tokens; add --yes to confirm",
            roselet_sync::store::KEPT
        )
        .into()),
        ["spaces"] => spaces(),
        ["machines"] => machines(),
        ["versions"] => versions(DEFAULT_SPACE),
        ["versions", space] => versions(space),
        ["health"] => health(),
        [] | ["help" | "-h" | "--help"] => {
            print!("{HELP}");
            Ok(())
        }
        ["-V" | "--version"] => {
            println!("roselet-sync {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            eprint!("{HELP}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn add(name: &str) -> Result<(), Failure> {
    let (space, machine) = split_name(name);
    let token = Access::new(&data()).add(space, machine)?;
    eprintln!("Token of {name}, shown only once. Paste it in Roselet on that machine:");
    println!("{token}");
    Ok(())
}

fn machines() -> Result<(), Failure> {
    for machine in Access::new(&data()).machines()? {
        let added = date(machine.created_at);
        println!("{}/{}\tadded {added}", machine.space, machine.name);
    }
    Ok(())
}

fn spaces() -> Result<(), Failure> {
    let data = data();
    let (access, store) = (Access::new(&data), Store::read_only(&data));
    let machines = access.machines()?;
    for space in access.spaces()? {
        let count = machines.iter().filter(|m| m.space == space).count();
        let versions = store.versions(&space)?;
        let size: u64 = versions.iter().map(|v| v.size).sum();
        let last = versions.first().map_or("never".into(), |v| date(v.at));
        println!("{space}\t{count} machines\tlast upload {last}\t{size} bytes");
    }
    Ok(())
}

fn versions(space: &str) -> Result<(), Failure> {
    let data = data();
    if !Access::new(&data).spaces()?.iter().any(|s| s == space) {
        return Err(access::Error::NoSpace.into());
    }
    for v in Store::read_only(&data).versions(space)? {
        let (at, size) = (date(v.at), v.size);
        println!("{}\t{at}\t{}\t{size} bytes", v.version, v.machine);
    }
    Ok(())
}

/// Date UTC `AAAA-MM-JJ hh:mm`, sans dépendance (calendrier grégorien, algorithme de Howard
/// Hinnant).
fn date(secs: u64) -> String {
    let (days, rest) = (secs / 86_400 + 719_468, secs % 86_400);
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let shifted = (5 * day + 2) / 153;
    let day = day - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year + era * 400 + u64::from(month <= 2);
    let (hour, minute) = (rest / 3_600, rest / 60 % 60);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

fn serve() -> Result<(), Failure> {
    let (data, address) = (data(), listen()?);
    create_dir(&data)?;
    let store = Store::open(&data)?;
    let access = Access::new(&data);
    if access.machines()?.is_empty() {
        eprintln!("No machine is allowed yet: run `roselet-sync add <machine>`.");
    }
    let app = server::router(store, access);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .map_err(|e| format!("cannot listen on {address}: {e}"))?;
        let address = listener.local_addr()?;
        eprintln!("Listening on http://{address}");
        let server = axum::serve(listener, app).with_graceful_shutdown(stopped());
        // Une connexion qui traîne ne retient pas l'arrêt ; une écriture commencée se termine
        // toujours (l'exécuteur l'attend avant de rendre la main).
        let late = async {
            stopped().await;
            tokio::time::sleep(STOP_TIMEOUT).await;
        };
        tokio::select! {
            result = server => result?,
            () = late => eprintln!("Stopped without waiting for the last connections"),
        }
        Ok(())
    })
}

/// Ctrl+C, ou l'arrêt demandé par Docker : les envois en cours se terminent.
async fn stopped() {
    let interrupt = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = interrupt => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = interrupt.await;
}

/// Pour le contrôle de santé de l'image Docker, qui n'a pas d'autre outil.
fn health() -> Result<(), Failure> {
    let mut address = listen()?;
    if address.ip().is_unspecified() {
        address.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    let wait = Duration::from_secs(3);
    let mut stream = TcpStream::connect_timeout(&address, wait)?;
    stream.set_read_timeout(Some(wait))?;
    stream.write_all(b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut answer = String::new();
    stream.take(1024).read_to_string(&mut answer)?;
    if answer.starts_with("HTTP/1.1 200") {
        println!("ok");
        Ok(())
    } else {
        Err("the server does not answer correctly".into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates_are_right_around_leap_years() {
        for (secs, expected) in [
            (0, "1970-01-01 00:00 UTC"),
            (951_782_399, "2000-02-28 23:59 UTC"),
            (951_782_400, "2000-02-29 00:00 UTC"),
            (1_798_416_000, "2026-12-28 00:00 UTC"),
            (4_107_542_400, "2100-03-01 00:00 UTC"),
        ] {
            assert_eq!(super::date(secs), expected);
        }
    }
}
