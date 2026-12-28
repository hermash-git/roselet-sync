//! Versions du fichier chiffré de chaque espace : un fichier par version,
//! `spaces/<espace>/versions/<numéro>_<machine>.age`. La version courante est celle qui a le
//! plus grand numéro.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::UNIX_EPOCH;

use serde::Serialize;

/// Versions gardées par espace, la courante comprise.
pub const KEPT: usize = 20;
/// Même limite que l'import de Roselet.
pub const MAX_SIZE: usize = 16 * 1024 * 1024;
/// Début de tout fichier age.
const AGE_HEADER: &[u8] = b"age-encryption.org/v1\n";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Version {
    pub version: u64,
    /// Machine qui l'a envoyée.
    pub machine: String,
    pub size: u64,
    /// Secondes Unix.
    pub at: u64,
}

#[derive(Debug)]
pub enum PutError {
    /// Une autre version est arrivée entre-temps (numéro courant).
    Conflict(u64),
    /// Pas un fichier age : un contenu en clair ne doit JAMAIS arriver sur ce disque.
    NotEncrypted,
    TooBig,
    Io(io::Error),
}

impl From<io::Error> for PutError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

pub(crate) fn spaces_dir(data: &Path) -> PathBuf {
    data.join("spaces")
}

pub(crate) fn versions_dir(data: &Path, space: &str) -> PathBuf {
    spaces_dir(data).join(space).join("versions")
}

pub struct Store {
    data: PathBuf,
    /// Une écriture à la fois par espace : comparer le numéro puis écrire ne doit faire qu'un,
    /// et personne n'attend l'envoi d'un autre.
    writing: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Tenu tant que le serveur tourne : deux serveurs sur le même dossier s'écraseraient.
    _lock: Option<File>,
}

fn parse_name(name: &str) -> Option<(u64, &str)> {
    let (number, machine) = name.strip_suffix(".age")?.split_once('_')?;
    let valid = crate::access::is_valid_name(machine);
    (number.len() == 20 && valid).then_some((number.parse().ok()?, machine))
}

impl Store {
    /// Pour le serveur : seul à écrire dans ce dossier.
    pub fn open(data: &Path) -> io::Result<Self> {
        let mut store = Self::read_only(data);
        crate::create_dir(&spaces_dir(data))?;
        let lock = File::create(data.join("server.lock"))?;
        lock.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => {
                io::Error::other("another server already uses this data folder")
            }
            std::fs::TryLockError::Error(e) => e,
        })?;
        store._lock = Some(lock);
        Ok(store)
    }

    /// Pour les commandes, pendant que le serveur tourne.
    pub fn read_only(data: &Path) -> Self {
        Self {
            data: data.into(),
            writing: Mutex::default(),
            _lock: None,
        }
    }

    fn files(&self, space: &str) -> io::Result<Vec<(u64, String, PathBuf)>> {
        let mut found = Vec::new();
        for entry in crate::entries(&versions_dir(&self.data, space))? {
            let name = entry.file_name();
            if let Some((number, machine)) = name.to_str().and_then(parse_name) {
                found.push((number, machine.to_owned(), entry.path()));
            }
        }
        found.sort_unstable_by_key(|(number, ..)| *number);
        Ok(found)
    }

    /// Numéro de la version courante, 0 si rien n'a encore été envoyé.
    pub fn current(&self, space: &str) -> io::Result<u64> {
        Ok(self.files(space)?.last().map_or(0, |(number, ..)| *number))
    }

    /// Versions gardées, de la plus récente à la plus ancienne.
    pub fn versions(&self, space: &str) -> io::Result<Vec<Version>> {
        let mut versions = Vec::new();
        for (version, machine, path) in self.files(space)?.into_iter().rev() {
            let meta = match std::fs::metadata(&path) {
                Ok(meta) => meta,
                // Retirée entre-temps par un envoi.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let at = meta.modified()?.duration_since(UNIX_EPOCH);
            versions.push(Version {
                version,
                machine,
                size: meta.len(),
                at: at.map_or(0, |d| d.as_secs()),
            });
        }
        Ok(versions)
    }

    /// Contenu d'une version (`None` : la courante) et son numéro.
    pub fn get(&self, space: &str, version: Option<u64>) -> io::Result<Option<(u64, Vec<u8>)>> {
        // Une version peut disparaître entre la liste et la lecture : on relit la liste.
        loop {
            let mut files = self.files(space)?.into_iter().rev();
            let Some((number, _, path)) = files.find(|(n, ..)| version.is_none_or(|v| v == *n))
            else {
                return Ok(None);
            };
            match std::fs::read(&path) {
                Ok(bytes) => return Ok(Some((number, bytes))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Range une nouvelle version, faite à partir de `base`. Refusée si `base` n'est plus la
    /// version courante : la machine doit d'abord fusionner.
    pub fn put(
        &self,
        space: &str,
        machine: &str,
        base: u64,
        bytes: &[u8],
    ) -> Result<u64, PutError> {
        if bytes.len() > MAX_SIZE {
            return Err(PutError::TooBig);
        }
        if !bytes.starts_with(AGE_HEADER) {
            return Err(PutError::NotEncrypted);
        }
        let writing = {
            let mut all = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(all.entry(space.to_owned()).or_default())
        };
        let _writing = writing.lock().unwrap_or_else(PoisonError::into_inner);
        let files = self.files(space)?;
        let current = files.last().map_or(0, |(number, ..)| *number);
        if base != current {
            return Err(PutError::Conflict(current));
        }
        let next = current + 1;
        let dir = versions_dir(&self.data, space);
        let path = dir.join(format!("{next:020}_{machine}.age"));
        crate::write_atomic(&path, bytes)?;
        // La nouvelle version est à l'abri : un ménage raté ne doit pas la faire refuser.
        let extra = (files.len() + 1).saturating_sub(KEPT);
        for (_, _, old) in &files[..extra] {
            if let Err(e) = std::fs::remove_file(old) {
                eprintln!("cannot remove old version {}: {e}", old.display());
            }
        }
        Ok(next)
    }
}
