//! Qui a accès à quoi. Un **espace** = une personne : son fichier, son historique, ses
//! machines. Un jeton appartient à une machine d'UN espace, et c'est lui seul qui dit dans
//! quel espace on est : aucune demande ne peut en nommer un autre.
//!
//! Un jeton n'est affiché qu'à sa création et n'est jamais écrit. `tokens/<empreinte>.json`
//! dit à qui il est : le retrouver ne demande pas de lire ceux des autres.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Espace utilisé quand on n'en nomme aucun (serveur d'une seule personne).
pub const DEFAULT_SPACE: &str = "default";
/// Début de chaque jeton, pour le reconnaître s'il traîne quelque part.
const PREFIX: &str = "roselet_";
const MAX_NAME: usize = 64;

#[derive(Debug)]
pub enum Error {
    /// Nom vide, trop long ou avec d'autres caractères que `A-Z a-z 0-9 . _ -`.
    Name,
    MachineExists,
    SpaceExists,
    NoMachine,
    NoSpace,
    Damaged(PathBuf, serde_json::Error),
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name => write!(
                f,
                "a name has 1 to {MAX_NAME} letters, digits, '.', '_' or '-', and starts with a letter or digit"
            ),
            Self::MachineExists => f.write_str("this machine already has a token; revoke it first"),
            Self::SpaceExists => f.write_str("this space already exists"),
            Self::NoMachine => f.write_str("no machine with this name in this space"),
            Self::NoSpace => {
                f.write_str("no space with this name; `roselet-sync create <space>` makes one")
            }
            Self::Damaged(path, e) => write!(f, "{} is damaged: {e}", path.display()),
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
    pub space: String,
    pub name: String,
    /// Secondes Unix.
    pub created_at: u64,
}

/// Ces noms servent dans des noms de fichiers.
pub fn is_valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `pc` → espace par défaut, `alice/pc` → espace `alice`.
pub fn split_name(text: &str) -> (&str, &str) {
    text.split_once('/').unwrap_or((DEFAULT_SPACE, text))
}

fn hex(bytes: &[u8]) -> String {
    use fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// SHA-256 du jeton. Un hachage lent serait inutile : le jeton a 256 bits de hasard, il ne se
/// devine pas.
fn fingerprint(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// Tout est relu à chaque demande : une révocation compte tout de suite, sans redémarrer.
pub struct Access {
    data: PathBuf,
}

impl Access {
    pub fn new(data: &Path) -> Self {
        Self { data: data.into() }
    }

    fn tokens(&self) -> PathBuf {
        self.data.join("tokens")
    }

    /// Un changement à la fois : deux commandes lancées ensemble ne se gênent pas.
    fn lock(&self) -> io::Result<File> {
        crate::create_dir(&self.data)?;
        let lock = File::create(self.data.join("access.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    /// Noms des espaces, dans l'ordre.
    pub fn spaces(&self) -> Result<Vec<String>, Error> {
        let mut names = Vec::new();
        for entry in crate::entries(&crate::store::spaces_dir(&self.data))? {
            if let Some(name) = entry.file_name().to_str().filter(|n| is_valid_name(n)) {
                names.push(name.to_owned());
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    pub fn create_space(&self, name: &str) -> Result<(), Error> {
        if !is_valid_name(name) {
            return Err(Error::Name);
        }
        let _lock = self.lock()?;
        self.create_space_locked(name)
    }

    fn create_space_locked(&self, name: &str) -> Result<(), Error> {
        // Une autre casse désignerait le même dossier sur certains disques.
        if self.spaces()?.iter().any(|s| s.eq_ignore_ascii_case(name)) {
            return Err(Error::SpaceExists);
        }
        crate::create_dir(&crate::store::versions_dir(&self.data, name))?;
        Ok(())
    }

    /// Supprime un espace : jetons d'abord, pour que plus rien n'arrive, puis les fichiers.
    pub fn delete_space(&self, name: &str) -> Result<(), Error> {
        let _lock = self.lock()?;
        if !self.spaces()?.iter().any(|s| s == name) {
            return Err(Error::NoSpace);
        }
        for (path, machine) in self.read_tokens()? {
            if machine.space == name {
                std::fs::remove_file(path)?;
            }
        }
        std::fs::remove_dir_all(crate::store::spaces_dir(&self.data).join(name))?;
        Ok(())
    }

    fn read_tokens(&self) -> Result<Vec<(PathBuf, Machine)>, Error> {
        let mut found = Vec::new();
        for entry in crate::entries(&self.tokens())? {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "json") {
                let machine = serde_json::from_slice(&std::fs::read(&path)?)
                    .map_err(|e| Error::Damaged(path.clone(), e))?;
                found.push((path, machine));
            }
        }
        Ok(found)
    }

    /// Machines autorisées, par espace puis par nom.
    pub fn machines(&self) -> Result<Vec<Machine>, Error> {
        let mut machines: Vec<Machine> = self.read_tokens()?.into_iter().map(|(_, m)| m).collect();
        machines.sort_unstable_by(|a, b| (&a.space, &a.name).cmp(&(&b.space, &b.name)));
        Ok(machines)
    }

    /// Ajoute une machine et renvoie son jeton, qui ne pourra plus être relu. Seul l'espace par
    /// défaut est créé au besoin : une faute de frappe ne doit pas ouvrir un espace vide.
    pub fn add(&self, space: &str, name: &str) -> Result<String, Error> {
        if !is_valid_name(space) || !is_valid_name(name) {
            return Err(Error::Name);
        }
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|e| Error::Io(io::Error::other(e.to_string())))?;
        let token = format!("{PREFIX}{}", hex(&random));

        let _lock = self.lock()?;
        if !self.spaces()?.iter().any(|s| s == space) {
            if space != DEFAULT_SPACE {
                return Err(Error::NoSpace);
            }
            self.create_space_locked(space)?;
        }
        let same = |m: &Machine| m.space == space && m.name.eq_ignore_ascii_case(name);
        if self.machines()?.iter().any(same) {
            return Err(Error::MachineExists);
        }
        let machine = Machine {
            space: space.to_owned(),
            name: name.to_owned(),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        crate::create_dir(&self.tokens())?;
        let path = self.tokens().join(format!("{}.json", fingerprint(&token)));
        let bytes = serde_json::to_vec(&machine).map_err(|e| Error::Damaged(path.clone(), e))?;
        crate::write_atomic(&path, &bytes)?;
        Ok(token)
    }

    pub fn revoke(&self, space: &str, name: &str) -> Result<(), Error> {
        let _lock = self.lock()?;
        let tokens = self.read_tokens()?;
        let mut found = tokens
            .iter()
            .filter(|(_, m)| m.space == space && m.name == name)
            .peekable();
        if found.peek().is_none() {
            return Err(Error::NoMachine);
        }
        for (path, _) in found {
            std::fs::remove_file(path)?;
            crate::sync_dir(path)?;
        }
        Ok(())
    }

    /// À qui est ce jeton. Chercher une empreinte ne renseigne pas sur le jeton, même en
    /// mesurant le temps de réponse.
    pub fn find(&self, token: &str) -> Result<Option<Machine>, Error> {
        if !token.starts_with(PREFIX) {
            return Ok(None);
        }
        let path = self.tokens().join(format!("{}.json", fingerprint(token)));
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| Error::Damaged(path, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}
