//! Opérations sur les fichiers, toujours confinées sous `BROWSE_ROOT`.
//! Les chemins échangés avec le navigateur sont relatifs à cette racine (`/videos/films`).

use std::collections::{BTreeSet, VecDeque};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use lazy_static::lazy_static;
use serde::Serialize;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Une corbeille par système de fichiers, pour que la mise à la corbeille soit un simple renommage.
const TRASH: &str = ".corbeille";
/// Dans chaque élément de la corbeille : le chemin d'origine et le contenu déplacé.
const TRASH_ORIGIN: &str = "origine";
const TRASH_CONTENT: &str = "contenu";
/// Fichiers en cours d'écriture, masqués dans les listes.
const PARTIAL: &str = ".partiel-";
const MAX_TEXT: u64 = 1024 * 1024;
const MAX_RESULTS: usize = 300;

#[derive(Debug)]
pub struct FileError(pub StatusCode, pub String);
pub type Result<T> = std::result::Result<T, FileError>;

pub fn refuse<T>(status: StatusCode, message: impl Into<String>) -> Result<T> {
    Err(FileError(status, message.into()))
}

impl IntoResponse for FileError {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

impl From<io::Error> for FileError {
    fn from(e: io::Error) -> Self {
        let (status, message) = match e.kind() {
            ErrorKind::NotFound => (StatusCode::NOT_FOUND, "Fichier ou dossier introuvable".to_string()),
            ErrorKind::PermissionDenied => (StatusCode::FORBIDDEN, "Permission refusée par le système".to_string()),
            ErrorKind::AlreadyExists => (StatusCode::CONFLICT, "Ce nom existe déjà".to_string()),
            ErrorKind::StorageFull => (StatusCode::INSUFFICIENT_STORAGE, "Espace disque insuffisant".to_string()),
            ErrorKind::Interrupted => (StatusCode::CONFLICT, "Opération annulée".to_string()),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, format!("Erreur : {e}")),
        };
        FileError(status, message)
    }
}

/* ---------- Chemins ---------- */

#[derive(Clone)]
pub struct Space {
    root: PathBuf,
    /// Dossiers en lecture seule : des applications y gardent leurs données.
    protected: Vec<PathBuf>,
}

impl Space {
    pub fn from_env() -> Result<Self> {
        let root = std::env::var("BROWSE_ROOT").unwrap_or_else(|_| "/stockage".to_string());
        let protected = std::env::var("PROTECTED_PATHS").unwrap_or_else(|_| "databases,immich_library".to_string());
        Self::new(Path::new(&root), &protected)
    }

    fn new(root: &Path, protected: &str) -> Result<Self> {
        let root = root.canonicalize()?;
        let protected = protected
            .split(',')
            .map(|p| p.trim().trim_matches('/'))
            .filter(|p| !p.is_empty())
            .map(|p| root.join(p))
            .collect();
        Ok(Self { root, protected })
    }

    pub fn relative(&self, path: &Path) -> String {
        format!("/{}", path.strip_prefix(&self.root).unwrap_or(Path::new("")).display())
    }

    /// Chemin réel d'un élément existant. Le dossier parent est résolu, pas l'élément lui-même :
    /// supprimer ou renommer un lien symbolique agit ainsi sur le lien et non sur sa cible.
    fn locate(&self, path: &str) -> Result<PathBuf> {
        let mut relative = PathBuf::new();
        for component in Path::new(path).components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) if name != TRASH => relative.push(name),
                _ => return refuse(StatusCode::FORBIDDEN, "Chemin refusé"),
            }
        }
        let Some(name) = relative.file_name() else { return Ok(self.root.clone()) };
        let parent = self.root.join(relative.parent().unwrap_or(Path::new(""))).canonicalize()?;
        let located = parent.join(name);
        fs::symlink_metadata(&located)?;
        self.check_inside(located)
    }

    fn check_inside(&self, path: PathBuf) -> Result<PathBuf> {
        if !path.starts_with(&self.root) || path.components().any(|c| c.as_os_str() == TRASH) {
            return refuse(StatusCode::FORBIDDEN, "Chemin hors de l'espace de stockage");
        }
        Ok(path)
    }

    /// Comme `locate`, en suivant aussi un éventuel lien final. Pour lire un contenu.
    pub fn resolve(&self, path: &str) -> Result<PathBuf> {
        self.check_inside(self.locate(path)?.canonicalize()?)
    }

    pub fn directory(&self, path: &str) -> Result<PathBuf> {
        let path = self.resolve(path)?;
        if !path.is_dir() {
            return refuse(StatusCode::BAD_REQUEST, "Ce n'est pas un dossier");
        }
        Ok(path)
    }

    fn is_protected(&self, path: &Path) -> bool {
        self.protected.iter().any(|p| path.starts_with(p))
    }

    /// Dossier dans lequel on peut écrire.
    pub fn writable_directory(&self, path: &str) -> Result<PathBuf> {
        let path = self.directory(path)?;
        if self.is_protected(&path) {
            return refuse(StatusCode::FORBIDDEN, "Ce dossier est protégé : une application y garde ses données");
        }
        Ok(path)
    }

    /// Élément que l'on peut renommer, déplacer ou supprimer.
    fn movable(&self, path: &str) -> Result<PathBuf> {
        let path = self.locate(path)?;
        let label = self.relative(&path);
        if path == self.root || self.is_protected(&path) || self.protected.iter().any(|p| p.starts_with(&path)) {
            return refuse(StatusCode::FORBIDDEN, format!("{label} est protégé"));
        }
        if is_mount_point(&path)? {
            return refuse(StatusCode::FORBIDDEN, format!("{label} est un volume de stockage, il ne peut pas être déplacé ni supprimé"));
        }
        Ok(path)
    }

    /// Racine du système de fichiers contenant `path`, sans sortir de l'espace.
    fn volume(&self, path: &Path) -> io::Result<PathBuf> {
        let device = fs::symlink_metadata(path)?.dev();
        let mut volume = path.to_path_buf();
        while volume != self.root {
            let Some(parent) = volume.parent() else { break };
            if fs::symlink_metadata(parent)?.dev() != device {
                break;
            }
            volume = parent.to_path_buf();
        }
        Ok(volume)
    }
}

fn is_mount_point(path: &Path) -> io::Result<bool> {
    let Some(parent) = path.parent() else { return Ok(true) };
    let metadata = fs::symlink_metadata(path)?;
    Ok(metadata.is_dir() && metadata.dev() != fs::symlink_metadata(parent)?.dev())
}

fn check_name(name: &str) -> Result<&str> {
    let forbidden = name.is_empty() || name == "." || name == ".." || name == TRASH;
    if forbidden || name.len() > 255 || name.contains(['/', '\0']) || name.starts_with(PARTIAL) {
        return refuse(StatusCode::BAD_REQUEST, "Nom invalide");
    }
    Ok(name)
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `rapport.pdf`, puis `rapport (2).pdf`… : rien n'est jamais écrasé.
fn free_name(directory: &Path, name: &str) -> PathBuf {
    let wanted = directory.join(name);
    if !exists(&wanted) {
        return wanted;
    }
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    (2..)
        .map(|n| directory.join(format!("{stem} ({n}){extension}")))
        .find(|path| !exists(path))
        .unwrap_or(wanted)
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Le serveur tourne en root : on rend au propriétaire du dossier ce qu'on y crée,
/// pour que les fichiers restent modifiables par le partage réseau.
fn adopt(path: &Path, mode: Option<u32>) -> io::Result<()> {
    let parent = fs::metadata(path.parent().unwrap_or(path))?;
    let own = fs::symlink_metadata(path)?;
    if (own.uid(), own.gid()) != (parent.uid(), parent.gid()) {
        // Hors root (développement), changer de propriétaire est refusé : sans conséquence.
        let _ = chown(path, Some(parent.uid()), Some(parent.gid()));
    }
    if let Some(mode) = mode {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn millis(metadata: &Metadata) -> u64 {
    metadata.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

/* ---------- Lecture ---------- */

#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub link: bool,
    pub size: u64,
    /// Millisecondes depuis 1970.
    pub modified: u64,
    /// Ne peut être ni renommé, ni déplacé, ni supprimé.
    pub protected: bool,
    /// Son contenu non plus ne peut pas être modifié.
    pub readonly: bool,
}

#[derive(Serialize)]
pub struct Listing {
    pub path: String,
    pub writable: bool,
    pub free: u64,
    pub total: u64,
    pub entries: Vec<Entry>,
}

fn entry(space: &Space, path: &Path) -> Option<Entry> {
    let own = fs::symlink_metadata(path).ok()?;
    let link = own.is_symlink();
    // Un lien cassé, ou qui sort de l'espace, reste visible mais n'est pas ouvert.
    let target = if link { fs::metadata(path).unwrap_or(own) } else { own };
    Some(Entry {
        // Un nom qui n'est pas en UTF-8 ne pourrait pas être redemandé au serveur.
        name: path.file_name()?.to_str()?.to_string(),
        path: space.relative(path),
        dir: target.is_dir(),
        link,
        size: if target.is_dir() { 0 } else { target.len() },
        modified: millis(&target),
        readonly: space.is_protected(path),
        protected: space.is_protected(path) || is_mount_point(path).unwrap_or(false),
    })
}

fn is_hidden_by_app(name: &str) -> bool {
    name == TRASH || name.starts_with(PARTIAL)
}

/// (libre, total) en octets.
fn disk_space(path: &Path) -> (u64, u64) {
    let disks = crate::state::DISKS.lock().unwrap();
    disks
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map_or((0, 0), |d| (d.available_space(), d.total_space()))
}

pub fn list(space: &Space, path: &str) -> Result<Listing> {
    let directory = space.directory(path)?;
    let entries = fs::read_dir(&directory)?
        .flatten()
        .filter(|e| !is_hidden_by_app(&e.file_name().to_string_lossy()))
        .filter_map(|e| entry(space, &e.path()))
        .collect();
    let (free, total) = disk_space(&directory);
    Ok(Listing {
        path: space.relative(&directory),
        writable: !space.is_protected(&directory),
        free,
        total,
        entries,
    })
}

/// Minuscules, sans accents, et `._-` lus comme des espaces : « ete » trouve « Été_2024 ».
fn simplify(text: &str) -> String {
    text.nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .map(|c| if matches!(c, '.' | '_' | '-') { ' ' } else { c })
        .collect()
}

/// Donne à `on_match` les éléments dont le nom contient tous les mots, les plus proches d'abord.
/// S'arrête à `MAX_RESULTS` ou dès que `stopped` : parcourir tout le disque peut prendre une minute.
pub fn search(
    space: &Space,
    directory: PathBuf,
    query: &str,
    hidden: bool,
    stopped: impl Fn() -> bool,
    mut on_match: impl FnMut(Entry),
) {
    let query = simplify(query);
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return;
    }
    // Les données des applications noieraient les résultats : on ne les parcourt que depuis l'intérieur.
    let skip_protected = !space.is_protected(&directory);
    let mut found = 0;
    let mut pending = VecDeque::from([directory]);
    while let Some(directory) = pending.pop_front() {
        for child in fs::read_dir(directory).into_iter().flatten().flatten() {
            if stopped() {
                return;
            }
            let name = child.file_name().to_string_lossy().into_owned();
            if is_hidden_by_app(&name) || (!hidden && name.starts_with('.')) {
                continue;
            }
            let path = child.path();
            let simple = simplify(&name);
            if words.iter().all(|word| simple.contains(word))
                && let Some(entry) = entry(space, &path)
            {
                on_match(entry);
                found += 1;
                if found >= MAX_RESULTS {
                    return;
                }
            }
            if child.file_type().is_ok_and(|t| t.is_dir()) && !(skip_protected && space.is_protected(&path)) {
                pending.push_back(path);
            }
        }
    }
}

#[derive(Serialize, Default, Debug, PartialEq)]
pub struct Usage {
    pub size: u64,
    pub files: u64,
    pub folders: u64,
}

fn measure(path: &Path, usage: &mut Usage) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        usage.folders += 1;
        for child in fs::read_dir(path)? {
            measure(&child?.path(), usage)?;
        }
    } else {
        usage.files += 1;
        usage.size += metadata.len();
    }
    Ok(())
}

pub fn usage(space: &Space, path: &str) -> Result<Usage> {
    let mut usage = Usage::default();
    measure(&space.locate(path)?, &mut usage)?;
    Ok(usage)
}

#[derive(Serialize)]
pub struct Text {
    pub content: String,
    pub modified: u64,
    pub writable: bool,
}

pub fn read_text(space: &Space, path: &str) -> Result<Text> {
    let path = space.resolve(path)?;
    let metadata = fs::metadata(&path)?;
    if !metadata.is_file() || metadata.len() > MAX_TEXT {
        return refuse(StatusCode::PAYLOAD_TOO_LARGE, "Fichier trop volumineux pour être affiché (1 Mo maximum)");
    }
    match String::from_utf8(fs::read(&path)?) {
        Ok(content) if !content.contains('\0') => {
            Ok(Text { content, modified: millis(&metadata), writable: !space.is_protected(&path) })
        }
        _ => refuse(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Ce fichier n'est pas du texte"),
    }
}

/* ---------- Écriture ---------- */

/// Fichier temporaire supprimé s'il n'est pas validé, y compris si l'envoi est interrompu.
pub struct PartialFile {
    path: PathBuf,
    kept: bool,
}

impl PartialFile {
    pub fn create(directory: &Path) -> io::Result<(Self, File)> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!("{PARTIAL}{stamp}-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        Ok((Self { path, kept: false }, file))
    }

    /// Donne au fichier son nom définitif, ou un nom voisin s'il est déjà pris.
    pub fn finish(mut self, name: &str) -> io::Result<PathBuf> {
        adopt(&self.path, Some(0o664))?;
        let target = free_name(self.path.parent().unwrap_or(Path::new("/")), name);
        rename_new(&self.path, &target)?;
        self.kept = true;
        Ok(target)
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if !self.kept {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Renomme sans jamais remplacer un élément existant.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    if exists(to) {
        return Err(ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

/// Dossier d'arrivée d'un envoi. `name` peut contenir des sous-dossiers (`photos/2026/a.jpg`),
/// créés au besoin. Renvoie le dossier et le nom du fichier.
pub fn upload_target(space: &Space, path: &str, name: &str) -> Result<(PathBuf, String)> {
    let mut directory = space.writable_directory(path)?;
    let mut parts: Vec<&str> = name.split('/').collect();
    let file = check_name(parts.pop().unwrap_or_default())?.to_string();
    for part in parts {
        let next = directory.join(check_name(part)?);
        match fs::create_dir(&next) {
            Ok(()) => adopt(&next, Some(0o775))?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        // Un sous-dossier existant peut être un lien ou un dossier protégé.
        directory = space.writable_directory(&space.relative(&next))?;
    }
    Ok((directory, file))
}

pub fn create(space: &Space, path: &str, name: &str, dir: bool) -> Result<()> {
    let target = space.writable_directory(path)?.join(check_name(name)?);
    if dir {
        fs::create_dir(&target)?;
        adopt(&target, Some(0o775))?;
    } else {
        File::create_new(&target)?;
        adopt(&target, Some(0o664))?;
    }
    Ok(())
}

pub fn write_text(space: &Space, path: &str, content: &str, modified: u64) -> Result<u64> {
    let path = space.resolve(path)?;
    let metadata = fs::metadata(&path)?;
    if space.is_protected(&path) || !metadata.is_file() {
        return refuse(StatusCode::FORBIDDEN, "Ce fichier est protégé");
    }
    if millis(&metadata) != modified {
        return refuse(StatusCode::CONFLICT, "Le fichier a changé entre-temps. Rouvrez-le avant de l'enregistrer.");
    }
    // Écrit à côté puis remplace : une coupure ne laisse jamais un fichier à moitié écrit.
    let (mut partial, mut file) = PartialFile::create(path.parent().unwrap_or(&path))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    fs::set_permissions(&partial.path, metadata.permissions())?;
    let _ = chown(&partial.path, Some(metadata.uid()), Some(metadata.gid()));
    fs::rename(&partial.path, &path)?;
    partial.kept = true;
    Ok(millis(&fs::metadata(&path)?))
}

pub fn rename(space: &Space, path: &str, name: &str) -> Result<()> {
    let from = space.movable(path)?;
    let to = from.with_file_name(check_name(name)?);
    if from == to {
        return Ok(());
    }
    // Sur un disque insensible à la casse, « a » et « A » sont le même fichier.
    let same = match (fs::symlink_metadata(&from), fs::symlink_metadata(&to)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()) && a.nlink() == 1,
        _ => false,
    };
    if same { fs::rename(&from, &to)? } else { rename_new(&from, &to)? }
    Ok(())
}

/* ---------- Corbeille ---------- */

#[derive(Serialize)]
pub struct Trashed {
    pub id: String,
    pub name: String,
    pub origin: String,
    pub dir: bool,
    pub size: u64,
    pub deleted: u64,
}

pub fn trash(space: &Space, paths: &[String]) -> Result<()> {
    // Tout vérifier avant de déplacer quoi que ce soit.
    let paths = paths.iter().map(|p| space.movable(p)).collect::<Result<Vec<_>>>()?;
    for path in paths {
        let bin = space.volume(&path)?.join(TRASH);
        if !exists(&bin) {
            fs::create_dir(&bin)?;
            adopt(&bin, Some(0o700))?;
        }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let slot = bin.join(stamp.to_string());
        fs::create_dir(&slot)?;
        fs::write(slot.join(TRASH_ORIGIN), space.relative(&path))?;
        if let Err(e) = fs::rename(&path, slot.join(TRASH_CONTENT)) {
            let _ = fs::remove_dir_all(&slot);
            return Err(e.into());
        }
    }
    Ok(())
}

fn bins(space: &Space) -> BTreeSet<PathBuf> {
    let disks = crate::state::DISKS.lock().unwrap();
    disks
        .iter()
        .map(|d| d.mount_point().to_path_buf())
        .filter(|mount| mount.starts_with(&space.root))
        .chain([space.root.clone()])
        .map(|volume| volume.join(TRASH))
        .filter(|bin| fs::symlink_metadata(bin).is_ok_and(|m| m.is_dir()))
        .collect()
}

pub fn list_trash(space: &Space) -> Vec<Trashed> {
    let mut items: Vec<Trashed> = bins(space)
        .iter()
        .flat_map(|bin| fs::read_dir(bin).into_iter().flatten().flatten())
        .filter_map(|slot| {
            let slot = slot.path();
            let origin = fs::read_to_string(slot.join(TRASH_ORIGIN)).ok()?;
            let metadata = fs::symlink_metadata(slot.join(TRASH_CONTENT)).ok()?;
            Some(Trashed {
                id: slot.strip_prefix(&space.root).ok()?.to_str()?.to_string(),
                name: name_of(Path::new(&origin)),
                origin,
                dir: metadata.is_dir(),
                size: if metadata.is_dir() { 0 } else { metadata.len() },
                deleted: name_of(&slot).parse::<u128>().ok().map_or(0, |nanos| (nanos / 1_000_000) as u64),
            })
        })
        .collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.deleted));
    items
}

/// N'accepte qu'un emplacement direct d'une des corbeilles.
fn trash_slot(space: &Space, id: &str) -> Result<PathBuf> {
    let slot = space.root.join(id);
    let numbered = name_of(&slot).bytes().all(|b| b.is_ascii_digit()) && slot.file_name().is_some();
    if !numbered || !slot.parent().is_some_and(|bin| bins(space).contains(bin)) || !exists(&slot) {
        return refuse(StatusCode::NOT_FOUND, "Élément absent de la corbeille");
    }
    Ok(slot)
}

pub fn restore(space: &Space, ids: &[String]) -> Result<()> {
    for id in ids {
        let slot = trash_slot(space, id)?;
        let origin = fs::read_to_string(slot.join(TRASH_ORIGIN))?;
        let origin = Path::new(origin.trim_start_matches('/'));
        let parent = origin.parent().unwrap_or(Path::new("")).to_string_lossy().into_owned();
        let name = name_of(origin);
        let Ok(directory) = space.writable_directory(&parent) else {
            return refuse(StatusCode::CONFLICT, format!("Le dossier d'origine de « {name} » n'existe plus : /{parent}"));
        };
        rename_new(&slot.join(TRASH_CONTENT), &free_name(&directory, check_name(&name)?))?;
        fs::remove_dir_all(&slot)?;
    }
    Ok(())
}

pub fn purge(space: &Space, ids: &[String]) -> Result<()> {
    for id in ids {
        fs::remove_dir_all(trash_slot(space, id)?)?;
    }
    Ok(())
}

/* ---------- Copies et déplacements en tâche de fond ---------- */

pub struct Job {
    id: u32,
    label: String,
    cut: bool,
    done: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
    /// `None` tant que la tâche tourne, puis `Ok` ou le message d'erreur.
    outcome: Mutex<Option<std::result::Result<(), String>>>,
}

#[derive(Serialize)]
pub struct JobStatus {
    pub id: u32,
    pub label: String,
    pub done: u64,
    pub total: u64,
    pub running: bool,
    pub error: Option<String>,
}

lazy_static! {
    static ref JOBS: Mutex<Vec<Arc<Job>>> = Mutex::new(Vec::new());
}

pub fn jobs() -> Vec<JobStatus> {
    JOBS.lock()
        .unwrap()
        .iter()
        .map(|job| {
            let outcome = job.outcome.lock().unwrap();
            JobStatus {
                id: job.id,
                label: job.label.clone(),
                done: job.done.load(Ordering::Relaxed),
                total: job.total.load(Ordering::Relaxed),
                running: outcome.is_none(),
                error: outcome.as_ref().and_then(|o| o.as_ref().err().cloned()),
            }
        })
        .collect()
}

pub fn cancel_job(id: u32) {
    if let Some(job) = JOBS.lock().unwrap().iter().find(|job| job.id == id) {
        job.cancelled.store(true, Ordering::Relaxed);
    }
}

pub fn transfer(space: &Space, paths: &[String], destination: &str, cut: bool) -> Result<u32> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let destination = space.writable_directory(destination)?;
    let sources = paths
        .iter()
        .map(|p| if cut { space.movable(p) } else { space.locate(p) })
        .collect::<Result<Vec<_>>>()?;
    if sources.is_empty() || sources.contains(&space.root) {
        return refuse(StatusCode::BAD_REQUEST, "Rien à coller");
    }
    if let Some(source) = sources.iter().find(|s| destination.starts_with(s)) {
        return refuse(StatusCode::BAD_REQUEST, format!("« {} » ne peut pas être collé dans lui-même", name_of(source)));
    }

    let what = match &sources[..] {
        [one] => name_of(one),
        many => format!("{} éléments", many.len()),
    };
    let job = Arc::new(Job {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        label: format!("{} de {what} vers {}", if cut { "Déplacement" } else { "Copie" }, space.relative(&destination)),
        cut,
        done: AtomicU64::new(0),
        total: AtomicU64::new(0),
        cancelled: AtomicBool::new(false),
        outcome: Mutex::new(None),
    });
    let mut jobs = JOBS.lock().unwrap();
    // On garde les tâches en cours et les dernières terminées, le temps que la page les affiche.
    let finished = jobs.iter().filter(|j| j.outcome.lock().unwrap().is_some()).count();
    let mut surplus = finished.saturating_sub(10);
    jobs.retain(|j| {
        let drop = surplus > 0 && j.outcome.lock().unwrap().is_some();
        surplus -= drop as usize;
        !drop
    });
    jobs.push(job.clone());

    let id = job.id;
    std::thread::spawn(move || {
        let outcome = run_transfer(&job, &sources, &destination, cut).map_err(|e| FileError::from(e).1);
        *job.outcome.lock().unwrap() = Some(outcome);
    });
    Ok(id)
}

fn run_transfer(job: &Job, sources: &[PathBuf], destination: &Path, cut: bool) -> io::Result<()> {
    let mut to_copy = Vec::new();
    for source in sources {
        if cut {
            if source.parent() == Some(destination) {
                continue;
            }
            // Instantané sur un même volume ; sinon il faut copier puis supprimer.
            match rename_new(source, &free_name(destination, &name_of(source))) {
                Ok(()) => continue,
                Err(e) if e.kind() == ErrorKind::CrossesDevices => {}
                Err(e) => return Err(e),
            }
        }
        to_copy.push(source);
    }
    let mut usage = Usage::default();
    for source in &to_copy {
        measure(source, &mut usage)?;
    }
    job.total.store(usage.size, Ordering::Relaxed);

    for source in to_copy {
        let target = free_name(destination, &name_of(source));
        if let Err(e) = copy_tree(job, source, &target) {
            // `target` vient d'être créé par cette copie : l'original est intact.
            let _ = if target.is_dir() { fs::remove_dir_all(&target) } else { fs::remove_file(&target) };
            return Err(e);
        }
        if cut {
            if fs::symlink_metadata(source)?.is_dir() { fs::remove_dir_all(source)? } else { fs::remove_file(source)? }
        }
    }
    Ok(())
}

fn copy_tree(job: &Job, from: &Path, to: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    let kind = metadata.file_type();
    if kind.is_symlink() {
        symlink(fs::read_link(from)?, to)?;
        return adopt(to, None);
    }
    if kind.is_dir() {
        fs::create_dir(to)?;
        for child in fs::read_dir(from)? {
            let child = child?;
            copy_tree(job, &child.path(), &to.join(child.file_name()))?;
        }
    } else if kind.is_file() {
        copy_file(job, from, to, &metadata)?;
    } else {
        return Err(io::Error::other(format!("{} n'est ni un fichier ni un dossier", from.display())));
    }
    adopt(to, Some(metadata.permissions().mode() & 0o777))
}

fn copy_file(job: &Job, from: &Path, to: &Path, metadata: &Metadata) -> io::Result<()> {
    let mut source = File::open(from)?;
    let mut target = File::create_new(to)?;
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        if job.cancelled.load(Ordering::Relaxed) {
            return Err(ErrorKind::Interrupted.into());
        }
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        target.write_all(&buffer[..read])?;
        job.done.fetch_add(read as u64, Ordering::Relaxed);
    }
    // Un déplacement supprime ensuite l'original : les données doivent être sur le disque.
    if job.cut {
        target.sync_all()?;
    }
    target.set_modified(metadata.modified()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox {
        base: PathBuf,
        space: Space,
    }

    impl Sandbox {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir().join(format!("dashboard-files-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(base.join("root/docs/sub")).unwrap();
            fs::create_dir_all(base.join("root/databases/pg")).unwrap();
            fs::create_dir_all(base.join("root-voisin")).unwrap();
            fs::write(base.join("secret"), "secret").unwrap();
            fs::write(base.join("root/docs/a.txt"), "bonjour").unwrap();
            fs::write(base.join("root/docs/sub/b.txt"), "salut").unwrap();
            fs::write(base.join("root/databases/pg/data"), "db").unwrap();
            symlink(&base, base.join("root/evasion")).unwrap();
            let space = Space::new(&base.join("root"), "databases").unwrap();
            Self { base, space }
        }
        fn has(&self, path: &str) -> bool {
            exists(&self.base.join("root").join(path))
        }
        fn wait(&self, id: u32) -> Option<String> {
            loop {
                let job = jobs().into_iter().find(|j| j.id == id).unwrap();
                if !job.running {
                    return job.error;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn stays_inside_the_root() {
        let s = Sandbox::new("inside");
        for path in ["../secret", "/docs/../../secret", "evasion", "evasion/secret", "/.corbeille", "../root-voisin"] {
            assert!(s.space.resolve(path).is_err(), "{path}");
            assert!(read_text(&s.space, path).is_err(), "{path}");
            assert!(list(&s.space, path).is_err(), "{path}");
        }
        assert!(trash(&s.space, &["evasion/secret".into()]).is_err());
        assert!(upload_target(&s.space, "/docs", "../x").is_err());
        assert!(upload_target(&s.space, "/", "evasion/x").is_err());
        assert!(create(&s.space, "/docs", "../x", true).is_err());
        assert!(rename(&s.space, "/docs/a.txt", "../a.txt").is_err());
        assert_eq!(s.space.resolve("/").unwrap(), s.space.root);
        // Supprimer un lien n'atteint pas sa cible.
        trash(&s.space, &["evasion".into()]).unwrap();
        assert!(s.base.join("secret").exists());
    }

    #[test]
    fn protects_application_data() {
        let s = Sandbox::new("protected");
        for path in ["/", "/databases", "/databases/pg", "/databases/pg/data"] {
            assert!(trash(&s.space, &[path.into()]).is_err(), "{path}");
            assert!(rename(&s.space, path, "x").is_err(), "{path}");
            assert!(transfer(&s.space, &[path.into()], "/docs", true).is_err(), "{path}");
        }
        assert!(create(&s.space, "/databases", "x", true).is_err());
        assert!(upload_target(&s.space, "/", "databases/x").is_err());
        assert!(transfer(&s.space, &["/docs/a.txt".into()], "/databases", false).is_err());
        assert!(write_text(&s.space, "/databases/pg/data", "", 0).is_err());
        assert_eq!(read_text(&s.space, "/databases/pg/data").unwrap().content, "db");
    }

    #[test]
    fn trash_restores_and_purges() {
        let s = Sandbox::new("trash");
        trash(&s.space, &["/docs/a.txt".into(), "/docs/sub".into()]).unwrap();
        assert!(!s.has("docs/a.txt") && !s.has("docs/sub"));
        let items = list_trash(&s.space);
        assert_eq!(items.len(), 2);
        assert!(list(&s.space, "/").unwrap().entries.iter().all(|e| e.name != TRASH));

        fs::write(s.base.join("root/docs/a.txt"), "nouveau").unwrap();
        let file = items.iter().find(|i| i.origin == "/docs/a.txt").unwrap();
        restore(&s.space, &[file.id.clone()]).unwrap();
        assert_eq!(read_text(&s.space, "/docs/a.txt").unwrap().content, "nouveau");
        assert_eq!(read_text(&s.space, "/docs/a (2).txt").unwrap().content, "bonjour");

        for id in ["docs", ".corbeille", ".corbeille/../docs", "", "docs/123"] {
            assert!(purge(&s.space, &[id.into()]).is_err(), "{id}");
        }
        let ids: Vec<String> = list_trash(&s.space).into_iter().map(|i| i.id).collect();
        purge(&s.space, &ids).unwrap();
        assert!(list_trash(&s.space).is_empty());
        assert!(s.has("docs/a.txt"));
    }

    #[test]
    fn copies_and_moves() {
        let s = Sandbox::new("transfer");
        let copy = transfer(&s.space, &["/docs".into()], "/", false).unwrap();
        assert_eq!(s.wait(copy), None);
        assert_eq!(read_text(&s.space, "/docs (2)/sub/b.txt").unwrap().content, "salut");
        assert!(s.has("docs/sub/b.txt"));

        let cut = transfer(&s.space, &["/docs/a.txt".into()], "/docs (2)/sub", true).unwrap();
        assert_eq!(s.wait(cut), None);
        assert!(s.has("docs (2)/sub/a.txt") && !s.has("docs/a.txt"));

        assert!(transfer(&s.space, &["/docs".into()], "/docs/sub", true).is_err());
        assert_eq!(usage(&s.space, "/docs (2)").unwrap(), Usage { size: 19, files: 3, folders: 2 });
    }

    #[test]
    fn edits_without_overwriting() {
        let s = Sandbox::new("edit");
        let text = read_text(&s.space, "/docs/a.txt").unwrap();
        let saved = write_text(&s.space, "/docs/a.txt", "au revoir", text.modified).unwrap();
        assert!(write_text(&s.space, "/docs/a.txt", "perdu", saved + 1).is_err());
        assert_eq!(read_text(&s.space, "/docs/a.txt").unwrap().content, "au revoir");
        assert!(create(&s.space, "/docs", "a.txt", false).is_err());
        assert!(rename(&s.space, "/docs/a.txt", "sub").is_err());

        let (directory, name) = upload_target(&s.space, "/docs", "neuf/x/a.txt").unwrap();
        let (partial, _) = PartialFile::create(&directory).unwrap();
        drop(partial);
        assert!(list(&s.space, "/docs/neuf/x").unwrap().entries.is_empty());
        for _ in 0..2 {
            let (partial, _) = PartialFile::create(&directory).unwrap();
            partial.finish(&name).unwrap();
        }
        assert!(s.has("docs/neuf/x/a.txt") && s.has("docs/neuf/x/a (2).txt"));
    }

    #[test]
    fn searches_names_loosely() {
        let s = Sandbox::new("search");
        // « É » en deux caractères, comme l'écrivent les Mac.
        for name in ["docs/E\u{301}te\u{301}_2024.JPG", "docs/sub/Le.Film.De.L'été.mkv", ".été", "databases/été"] {
            fs::write(s.base.join("root").join(name), "").unwrap();
        }
        let find = |path: &str, query: &str, hidden: bool| {
            let mut names = Vec::new();
            search(&s.space, s.space.directory(path).unwrap(), query, hidden, || false, |e| names.push(e.path));
            names
        };
        let all = find("/", "ete", false);
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(all[1].ends_with(".mkv"), "le plus proche d'abord");
        assert_eq!(find("/", "ÉTÉ film", false).len(), 1);
        assert_eq!(find("/", "ete", true).len(), 3);
        assert_eq!(find("/databases", "ete", false).len(), 1);
        assert!(find("/", " . ", false).is_empty());

        let mut found = 0;
        search(&s.space, s.space.directory("/").unwrap(), "ete", false, || true, |_| found += 1);
        assert_eq!(found, 0);
    }
}
