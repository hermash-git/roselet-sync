//! Serveur de synchronisation de Roselet : pour chaque personne (un « espace »), il garde UN
//! fichier chiffré et son numéro de version. Il ne peut pas le lire : la clé ne quitte jamais les machines, et c'est l'app qui
//! fusionne (étape 40 de Roselet).

pub mod access;
pub mod server;
pub mod store;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// Crée le dossier de données (0700 sous Unix).
pub fn create_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Contenu d'un dossier, vide s'il n'existe pas.
fn entries(dir: &Path) -> io::Result<Vec<std::fs::DirEntry>> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Ouvre (ou crée) un fichier lisible par son seul propriétaire.
fn open_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Écrit `path` d'un seul coup : une coupure laisse l'ancien contenu ou le nouveau, jamais un
/// morceau.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = Path::new(&tmp);
    let written = (|| {
        let mut file = open_private(tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(tmp, path)
    })();
    if written.is_err() {
        // Disque plein : ne pas garder la place prise par le morceau.
        let _ = std::fs::remove_file(tmp);
        return written;
    }
    sync_dir(path)
}

/// Le renommage lui-même doit survivre à une coupure de courant.
fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
