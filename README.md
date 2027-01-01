**English** · [Français](README.fr.md)

# roselet-sync

A small server for your own [Roselet](https://github.com/hermash-git/Roselet) machines. It keeps **one encrypted file** and its version number, and **cannot read it**: the key never leaves your machines, and Roselet does the merging.

> Status: works with **Roselet 0.6.0 or newer**, in Settings › Sync. Synchronisation is still **experimental** there: make an encrypted export first (Settings › Import and export).

One program of about 1 MB, no database, no web page. It serves one person, or several who never see each other ([spaces](#several-people)).

## Install with Docker

For a PC (amd64) or a Raspberry Pi with a 64-bit system (arm64).

1. Copy [compose.yml](compose.yml) into a folder and start it:

   ```sh
   docker compose up -d
   ```

2. Allow each machine. The token is shown **once**:

   ```sh
   docker compose exec roselet-sync /roselet-sync add my-pc
   ```

3. Put HTTPS in front. With Tailscale, only your own devices can reach it:

   ```sh
   sudo tailscale serve --bg --https=8470 http://127.0.0.1:8470
   ```

   The address is then `https://<machine>.<tailnet>.ts.net:8470`. Any other HTTPS proxy works; allow uploads of 16 MB (`client_max_body_size 16m;` with nginx).

**Never open the port itself to the Internet**: without HTTPS, the tokens travel in clear.

## Commands

| Command | Use |
|---|---|
| `add <machine>` | allow a machine and show its token |
| `revoke <machine>` | refuse a machine at once, without touching the others |
| `machines` | list the allowed machines |
| `versions [<space>]` | list the kept versions |

A machine is lost or stolen: revoke it. It keeps what it had already downloaded, protected by its master password: change the passwords that matter.

## Several people

Give each person a **space**: their own file, history, machines and synchronisation key. A token opens only its own space, and nothing shows that the others exist.

```sh
docker compose exec roselet-sync /roselet-sync create alice
docker compose exec roselet-sync /roselet-sync add alice/laptop
```

`spaces` lists them with their size, and `delete alice --yes` removes a space with its file, its history and its tokens. A space takes 320 MB at most (20 versions of 16 MB), and one busy space does not hold up the others.

Spaces are not for sharing hosts between people. Whoever runs the server cannot read the files, but sees the names of the spaces and machines, dates and sizes, and can delete a file. With Tailscale, the other person also needs access to your machine (a Tailscale share, for example).

## What the server knows

- **Knows:** the names of the spaces and machines, when each one sent a file, and the size of the file.
- **Does not know:** hosts, users, passwords, keys, settings, nor the key of the file. A file that is not encrypted is refused.
- **Someone who takes over the server** can delete the file, or give back an old one. They cannot read it or make a false one.
- Tokens are 256 random bits; only their SHA-256 is kept. Tokens and contents are never written to the log.
- The program runs without administrator rights, on a read-only system, and only writes to `/data`.

## Backup

Everything is in the `data` volume: `spaces/` (the last 20 versions of each space, encrypted) and `tokens/` (names and token fingerprints). Copy it whenever you like, even while the server is running.

## Without Docker

```sh
cargo build --release
ROSELET_SYNC_DATA=/srv/roselet-sync ./target/release/roselet-sync serve
```

`ROSELET_SYNC_LISTEN` changes the address and port (default `127.0.0.1:8470`).

## Protocol

Every request needs `Authorization: Bearer <token>`, except `/v1/health`.

| Request | Answer |
|---|---|
| `GET /v1/data` | current file, its number in the `roselet-version` header; 204 if there is none yet |
| `GET /v1/data/{n}` | version `n`, if it is still kept |
| `GET /v1/versions` | kept versions: `version`, `machine`, `size`, `at` (JSON, newest first) |
| `PUT /v1/data` | new version made from the number given in `roselet-base` (0 the first time) |

A `PUT` gives 409 and the current number if another version came first: nothing is written, the machine merges and tries again. Other refusals: 401 (token), 413 (more than 16 MB), 422 (not an age file), 428 (no `roselet-base`), 429 (too many wrong tokens), 503 (busy).

## License

`MIT OR Apache-2.0`
