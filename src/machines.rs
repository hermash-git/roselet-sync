//! Machines autorisées : un nom et l'empreinte de leur jeton. Le jeton lui-même n'est affiché
//! qu'à sa création et n'est jamais écrit.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Début de chaque jeton, pour le reconnaître s'il traîne quelque part.
const PREFIX: &str = "roselet_";
const MAX_NAME: usize = 64;

#[derive(Debug)]
pub enum Error {
    /// Nom vide, trop long ou avec d'autres caractères que `A-Z a-z 0-9 . _ -`.
    Name,
    Exists,
    Unknown,
    /// `machines.json` illisible : jamais réécrit, sinon toutes les machines seraient perdues.
    Damaged(serde_json::Error),
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name => write!(
                f,
                "a machine name has 1 to {MAX_NAME} letters, digits, '.', '_' or '-', and starts with a letter or digit"
            ),
            Self::Exists => f.write_str("this machine already has a token; revoke it first"),
            Self::Unknown => f.write_str("no machine with this name"),
            Self::Damaged(e) => write!(f, "machines.json is damaged: {e}"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub name: String,
    /// SHA-256 du jeton, en hexadécimal. Un hachage lent serait inutile : le jeton a 256 bits
    /// de hasard, il ne se devine pas.
    token_sha256: String,
    /// Secondes Unix.
    pub created_at: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Contents {
    machines: Vec<Machine>,
}

/// Le nom sert aussi dans les noms de fichiers des versions.
pub fn is_valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn hex(bytes: &[u8]) -> String {
    use fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn fingerprint(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// Relu à chaque demande : une révocation compte tout de suite, sans redémarrer le serveur.
pub struct Machines {
    file: PathBuf,
}

impl Machines {
    pub fn new(data: &Path) -> Self {
        Self {
            file: data.join("machines.json"),
        }
    }

    fn read(&self) -> Result<Contents, Error> {
        match std::fs::read(&self.file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(Error::Damaged),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Contents::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Change le fichier sous verrou : deux commandes lancées ensemble ne se perdent pas.
    fn change<T>(&self, f: impl FnOnce(&mut Contents) -> Result<T, Error>) -> Result<T, Error> {
        let lock = File::create(self.file.with_extension("lock"))?;
        lock.lock()?;
        let mut contents = self.read()?;
        let result = f(&mut contents)?;
        let bytes = serde_json::to_vec_pretty(&contents).map_err(Error::Damaged)?;
        crate::write_atomic(&self.file, &bytes)?;
        Ok(result)
    }

    pub fn list(&self) -> Result<Vec<Machine>, Error> {
        Ok(self.read()?.machines)
    }

    /// Ajoute une machine et renvoie son jeton, qui ne pourra plus être relu.
    pub fn add(&self, name: &str) -> Result<String, Error> {
        if !is_valid_name(name) {
            return Err(Error::Name);
        }
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|e| Error::Io(io::Error::other(e.to_string())))?;
        let token = format!("{PREFIX}{}", hex(&random));
        self.change(|contents| {
            // Même nom avec une autre casse : impossible à distinguer dans une liste.
            let same = |m: &Machine| m.name.eq_ignore_ascii_case(name);
            if contents.machines.iter().any(same) {
                return Err(Error::Exists);
            }
            contents.machines.push(Machine {
                name: name.to_owned(),
                token_sha256: fingerprint(&token),
                created_at: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
            });
            Ok(())
        })?;
        Ok(token)
    }

    pub fn revoke(&self, name: &str) -> Result<(), Error> {
        self.change(|contents| {
            let before = contents.machines.len();
            contents.machines.retain(|m| m.name != name);
            if contents.machines.len() == before {
                return Err(Error::Unknown);
            }
            Ok(())
        })
    }

    /// Machine à qui appartient ce jeton. Comparer des empreintes ne renseigne pas sur le
    /// jeton, même en mesurant le temps de réponse.
    pub fn find(&self, token: &str) -> Result<Option<String>, Error> {
        if !token.starts_with(PREFIX) {
            return Ok(None);
        }
        let wanted = fingerprint(token);
        let machines = self.read()?.machines;
        let found = machines.into_iter().find(|m| m.token_sha256 == wanted);
        Ok(found.map(|m| m.name))
    }
}
