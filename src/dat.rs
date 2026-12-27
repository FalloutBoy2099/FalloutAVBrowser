//! Archives .DAT de Fallout 1 (DAT1, LZSS) et Fallout 2 (DAT2, zlib), lues comme des dossiers virtuels.
//!
//! Un fichier contenu dans une archive est désigné par un chemin « normal » :
//! `C:\Jeux\master.dat\art\critters\hmjmpsaa.frm`. Toutes les fonctions du programme qui prennent un
//! `Path` passent par [`read_any`] / [`exists_any`] et fonctionnent donc sans traitement particulier.

use anyhow::{Result, anyhow, bail};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DatKind {
    Dat1,
    Dat2,
    /// Archives Troika (Arcanum, Temple of Elemental Evil) : index et pied de page « 1TAD » en fin de fichier.
    Troika,
    /// Archive ZIP (chaque entrée est lue par son index).
    Zip,
    /// Archive 7z (les archives « solides » se décompressent depuis le début de leur bloc).
    SevenZ,
}

#[derive(Clone, Debug)]
pub struct DatEntry {
    /// Chemin dans l'archive, séparateur `/`, casse d'origine.
    pub path: String,
    pub flags: u32,
    pub offset: u64,
    pub size: u64,
    pub packed: u64,
}

impl DatEntry {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

#[derive(Default)]
struct DirIndex {
    subdirs: Vec<String>,
    files: Vec<usize>,
}

pub struct Dat {
    pub path: PathBuf,
    pub kind: DatKind,
    pub entries: Vec<DatEntry>,
    lookup: HashMap<String, usize>,
    dirs: HashMap<String, DirIndex>,
    /// Lecteur ZIP / 7z ouvert à la demande et conservé (ouvrir une grosse archive coûte cher).
    handle: Mutex<Option<Handle>>,
}

enum Handle {
    Zip(zip::ZipArchive<std::io::BufReader<std::fs::File>>),
    Seven(Box<sevenz_rust2::ArchiveReader<std::fs::File>>),
}

/// Chemin interne normalisé (séparateur `/`). Les composants `.`, `..` et vides sont supprimés et `:` remplacé :
/// un nom d'entrée ne peut donc pas désigner un chemin hors du dossier de sortie lors d'une extraction ou d'une conversion.
fn norm(s: &str) -> String {
    s.replace('\\', "/").split('/').filter(|c| !c.is_empty() && *c != "." && *c != "..").map(|c| c.replace(':', "_")).collect::<Vec<_>>().join("/")
}

/// Taille absolue au-delà de laquelle une entrée est refusée, quelle que soit la mémoire disponible (valeur manifestement forgée).
const MAX_ENTRY: u64 = 64 << 30;

/// Taille décompressée maximale d'un bloc 7z que l'on accepte de décoder pour lire un seul fichier : elle borne le temps de
/// décompression (la mémoire, elle, est bornée par la taille de l'entrée demandée).
const MAX_7Z_BLOCK: u64 = 16 << 30;

/// Mémoire disponible pour le processus (octets), quand le système la fournit.
fn available_memory() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY : la structure est initialisée avec sa taille, comme l'exige l'API.
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut m) != 0 {
                return Some(m.ullAvailPageFile.min(m.ullAvailVirtual));
            }
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        let t = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = t.lines().find(|l| l.starts_with("MemAvailable:"))?.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb * 1024)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

/// Refuse (au lieu de laisser le système abandonner le programme) une lecture qui ne tiendrait pas en mémoire. Le double de
/// la taille est réclamé : le décodage fait ensuite des copies.
fn check_size(bytes: u64) -> Result<()> {
    if bytes > MAX_ENTRY {
        bail!("entrée trop volumineuse ({} Mo)", bytes >> 20);
    }
    if bytes > 128 << 20
        && let Some(avail) = available_memory()
        && bytes.saturating_mul(2) > avail
    {
        bail!("mémoire insuffisante : {} Mo nécessaires, {} Mo disponibles", bytes >> 20, avail >> 20);
    }
    Ok(())
}

/// Vecteur de `n` octets à zéro, ou une erreur si la mémoire manque.
fn alloc(n: usize) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| anyhow!("mémoire insuffisante ({} Mo)", n >> 20))?;
    v.resize(n, 0);
    Ok(v)
}

/// Lit `r` en entier ; refuse un flux plus long que `expected` (+ 1 Mo de tolérance) au lieu de le tronquer en silence.
fn read_all(mut r: impl Read, expected: u64) -> Result<Vec<u8>> {
    let limit = expected.saturating_add(1 << 20);
    let mut out = Vec::new();
    out.try_reserve(expected.min(64 << 20) as usize).map_err(|_| anyhow!("mémoire insuffisante"))?;
    let mut chunk = vec![0u8; 1 << 20];
    loop {
        let n = r.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        if out.len() as u64 + n as u64 > limit {
            bail!("données plus longues que la taille annoncée ({} Mo)", expected >> 20);
        }
        out.try_reserve(n).map_err(|_| anyhow!("mémoire insuffisante"))?;
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

/// Ouvre un fichier en lecture sans empêcher les autres programmes de le renommer, le remplacer ou le supprimer (Windows verrouille
/// sinon un fichier ouvert : une archive ZIP / 7z gardée ouverte par le programme ne pourrait plus être modifiée).
fn open_shared(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0x1 | 0x2 | 0x4); // FILE_SHARE_READ | WRITE | DELETE
    }
    o.open(path)
}

/// Empreinte d'un fichier d'archive : si elle change, l'index en cache n'est plus valable.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

fn stamp(path: &Path) -> Stamp {
    let m = std::fs::metadata(path).ok();
    Stamp { len: m.as_ref().map_or(0, |m| m.len()), modified: m.and_then(|m| m.modified().ok()) }
}

/// Une archive du cache : elle n'est analysée qu'une fois, par le premier thread qui la demande, sans bloquer les autres archives.
struct Slot {
    stamp: Stamp,
    cell: Arc<OnceLock<std::result::Result<Arc<Dat>, String>>>,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, Slot>> {
    static C: OnceLock<Mutex<HashMap<PathBuf, Slot>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Oublie l'index d'une archive (après « Actualiser » : elle a pu changer sur le disque) ; son fichier est alors refermé.
pub fn forget(path: &Path) {
    cache().lock().unwrap_or_else(|e| e.into_inner()).remove(path);
}

/// Extension d'archive : `.dat`, `.zip`, `.7z`, ou `.patch0` à `.patch9` (correctifs d'Arcanum, même format que `.dat`).
pub fn is_dat_ext(p: &Path) -> bool {
    p.extension()
        .map(|e| {
            let e = e.to_string_lossy().to_ascii_lowercase();
            e == "dat" || e == "zip" || e == "7z" || (e.len() == 6 && e.starts_with("patch") && e.as_bytes()[5].is_ascii_digit())
        })
        .unwrap_or(false)
}

/// Découpe `…/master.dat/art/x.frm` en (archive, chemin interne `art/x.frm`).
pub fn split(path: &Path) -> Option<(PathBuf, String)> {
    for a in path.ancestors() {
        if is_dat_ext(a) && a.is_file() {
            let rest = path.strip_prefix(a).ok()?;
            let inner: Vec<String> = rest.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
            return Some((a.to_path_buf(), inner.join("/")));
        }
    }
    None
}

/// Le chemin désigne-t-il l'intérieur d'une archive (ou l'archive elle-même) ?
pub fn is_virtual(path: &Path) -> bool {
    split(path).is_some()
}

#[derive(PartialEq, Eq, Debug)]
pub enum Stat {
    File,
    Dir,
}

/// État d'un chemin virtuel : fichier, dossier (y compris la racine de l'archive) ou inexistant.
pub fn stat(path: &Path) -> Option<Stat> {
    let (arch, inner) = split(path)?;
    let dat = Dat::open(&arch).ok()?;
    let inner = norm(&inner);
    if inner.is_empty() {
        return Some(Stat::Dir);
    }
    let key = inner.to_lowercase();
    if dat.lookup.contains_key(&key) {
        Some(Stat::File)
    } else if dat.dirs.contains_key(&key) {
        Some(Stat::Dir)
    } else {
        None
    }
}

pub fn read_any(path: &Path) -> Result<Vec<u8>> {
    if let Some((arch, inner)) = split(path) {
        let dat = Dat::open(&arch)?;
        let idx = dat.find(&inner).ok_or_else(|| anyhow!("{} : absent de l'archive", path.display()))?;
        return dat.read(idx);
    }
    std::fs::read(path).map_err(|e| anyhow!("{}: {e}", path.display()))
}

pub fn exists_any(path: &Path) -> bool {
    if let Some((arch, inner)) = split(path) {
        return Dat::open(&arch).map(|d| d.find(&inner).is_some()).unwrap_or(false);
    }
    path.is_file()
}

/// Dossier réel qui contient le fichier (pour une archive : le dossier de l'archive).
pub fn real_parent(path: &Path) -> Option<PathBuf> {
    match split(path) {
        Some((arch, _)) => arch.parent().map(|p| p.to_path_buf()),
        None => path.parent().map(|p| p.to_path_buf()),
    }
}

/// Fichiers (récursifs) d'un dossier virtuel : (chemin complet, chemin relatif au dossier).
pub fn walk(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let Some((arch, inner)) = split(dir) else { return Vec::new() };
    let Ok(dat) = Dat::open(&arch) else { return Vec::new() };
    let norm_inner = norm(&inner);
    let prefix_parts: Vec<String> = if norm_inner.is_empty() { Vec::new() } else { norm_inner.split('/').map(str::to_lowercase).collect() };
    let mut v = Vec::new();
    for e in &dat.entries {
        let rel = if prefix_parts.is_empty() {
            e.path.as_str()
        } else {
            let mut rest = e.path.as_str();
            let mut matched = true;
            for part in &prefix_parts {
                let Some((head, tail)) = rest.split_once('/') else {
                    matched = false;
                    break;
                };
                if head.to_lowercase() != *part {
                    matched = false;
                    break;
                }
                rest = tail;
            }
            if !matched || rest.is_empty() {
                continue;
            }
            rest
        };
        let mut full = arch.clone();
        for c in e.path.split('/') {
            full.push(c);
        }
        v.push((full, PathBuf::from(rel.replace('/', std::path::MAIN_SEPARATOR_STR))));
    }
    v
}

impl Dat {
    pub fn open(path: &Path) -> Result<Arc<Dat>> {
        let st = stamp(path);
        // Le verrou global ne sert qu'à trouver (ou créer) la case de l'archive ; l'analyse se fait hors de lui. Plusieurs threads qui
        // ouvrent la même archive en même temps ne la lisent qu'une fois, et une archive modifiée sur le disque est relue.
        let cell = {
            let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
            match c.get(path) {
                Some(slot) if slot.stamp == st => slot.cell.clone(),
                _ => {
                    let cell = Arc::new(OnceLock::new());
                    c.insert(path.to_path_buf(), Slot { stamp: st, cell: cell.clone() });
                    cell
                }
            }
        };
        match cell.get_or_init(|| Dat::parse(path).map(Arc::new).map_err(|e| e.to_string())) {
            Ok(d) => Ok(d.clone()),
            Err(e) => {
                // Ne pas garder en cache une erreur potentiellement transitoire.
                let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
                if c.get(path).is_some_and(|s| Arc::ptr_eq(&s.cell, &cell)) {
                    c.remove(path);
                }
                Err(anyhow!("{e}"))
            }
        }
    }

    pub fn find(&self, inner: &str) -> Option<usize> {
        self.lookup.get(&norm(inner).to_lowercase()).copied()
    }

    /// (sous-dossiers, fichiers) d'un dossier interne (`""` = racine).
    pub fn children(&self, dir: &str) -> (Vec<String>, Vec<&DatEntry>) {
        match self.dirs.get(&norm(dir).to_lowercase()) {
            Some(d) => (d.subdirs.clone(), d.files.iter().map(|&i| &self.entries[i]).collect()),
            None => (Vec::new(), Vec::new()),
        }
    }

    fn build(path: &Path, kind: DatKind, entries: Vec<DatEntry>) -> Dat {
        let mut lookup = HashMap::with_capacity(entries.len());
        let mut dirs: HashMap<String, DirIndex> = HashMap::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        dirs.entry(String::new()).or_default();
        for (i, e) in entries.iter().enumerate() {
            let lower = e.path.to_lowercase();
            lookup.insert(lower.clone(), i);
            let comps: Vec<&str> = e.path.split('/').collect();
            // Dossiers parents.
            let mut parent = String::new();
            for c in &comps[..comps.len() - 1] {
                let child = if parent.is_empty() { c.to_lowercase() } else { format!("{parent}/{}", c.to_lowercase()) };
                if seen.insert((parent.clone(), c.to_lowercase())) {
                    dirs.entry(parent.clone()).or_default().subdirs.push(c.to_string());
                }
                dirs.entry(child.clone()).or_default();
                parent = child;
            }
            dirs.entry(parent).or_default().files.push(i);
        }
        Dat { path: path.to_path_buf(), kind, entries, lookup, dirs, handle: Mutex::new(None) }
    }

    fn parse(path: &Path) -> Result<Dat> {
        let mut f = open_shared(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
        let len = f.metadata()?.len();
        if len < 16 {
            bail!("archive DAT trop courte");
        }
        // ZIP et 7z se reconnaissent à leur signature de début de fichier.
        let mut magic = [0u8; 6];
        f.read_exact(&mut magic)?;
        f.seek(SeekFrom::Start(0))?;
        if magic.starts_with(b"PK\x03\x04") || magic.starts_with(b"PK\x05\x06") {
            return Ok(Dat::build(path, DatKind::Zip, parse_zip(path)?));
        }
        if magic == [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C] {
            return Ok(Dat::build(path, DatKind::SevenZ, parse_sevenz(path)?));
        }
        // Troika : 16 octets d'empreinte, « 1TAD », un entier, puis la taille de l'index + du pied de page (28 octets).
        if len >= 32 {
            f.seek(SeekFrom::Start(len - 28))?;
            let mut tail = [0u8; 28];
            f.read_exact(&mut tail)?;
            let total = u32::from_le_bytes(tail[24..28].try_into().unwrap()) as u64;
            if &tail[16..20] == b"1TAD" && total >= 32 && total <= len {
                let idx_len = total - 28;
                check_size(idx_len)?;
                f.seek(SeekFrom::Start(len - total))?;
                let mut index = alloc(idx_len as usize)?;
                f.read_exact(&mut index)?;
                let entries = parse_troika(&index)?;
                return Ok(Dat::build(path, DatKind::Troika, entries));
            }
        }
        // DAT2 : pied de page (taille de l'arbre, taille du fichier), petit-boutiste.
        f.seek(SeekFrom::Start(len - 8))?;
        let mut foot = [0u8; 8];
        f.read_exact(&mut foot)?;
        let tree_size = u32::from_le_bytes(foot[0..4].try_into().unwrap()) as u64;
        let data_size = u32::from_le_bytes(foot[4..8].try_into().unwrap()) as u64;
        if data_size == len && tree_size + 8 <= len && tree_size >= 4 {
            check_size(tree_size)?;
            let base = len - data_size;
            f.seek(SeekFrom::Start(len - 8 - tree_size))?;
            let mut tree = alloc(tree_size as usize)?;
            f.read_exact(&mut tree)?;
            let entries = parse_dat2(&tree, base)?;
            return Ok(Dat::build(path, DatKind::Dat2, entries));
        }
        // DAT1 : en-tête gros-boutiste ; l'index est en tête de fichier, on lit de plus en plus large jusqu'à pouvoir l'analyser.
        let mut size = (1u64 << 20).min(len);
        loop {
            check_size(size)?;
            f.seek(SeekFrom::Start(0))?;
            let mut head = alloc(size as usize)?;
            f.read_exact(&mut head)?;
            match parse_dat1(&head) {
                Ok(entries) => return Ok(Dat::build(path, DatKind::Dat1, entries)),
                Err(e) if e.to_string().contains("tronqué") && size < len => size = (size * 4).min(len),
                Err(e) => bail!("{} : archive DAT non reconnue ({e})", path.display()),
            }
        }
    }

    /// Lecture d'une entrée de ZIP ou de 7z (lecteur ouvert à la première demande).
    fn read_archive(&self, idx: usize) -> Result<Vec<u8>> {
        let e = &self.entries[idx];
        let mut guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(match self.kind {
                DatKind::Zip => {
                    let f = open_shared(&self.path)?;
                    Handle::Zip(zip::ZipArchive::new(std::io::BufReader::new(f)).map_err(|e| anyhow!("zip : {e}"))?)
                }
                _ => Handle::Seven(Box::new(sevenz_rust2::ArchiveReader::new(open_shared(&self.path)?, sevenz_rust2::Password::empty()).map_err(|e| anyhow!("7z : {e}"))?)),
            });
        }
        match guard.as_mut().unwrap() {
            Handle::Zip(z) => {
                let mut f = z.by_index(e.offset as usize).map_err(|e| anyhow!("zip : {e}"))?;
                let size = f.size();
                check_size(size)?;
                read_all(&mut f, size).map_err(|e| anyhow!("zip : {e}"))
            }
            Handle::Seven(r) => {
                // Les tailles annoncées par l'archive bornent la mémoire : on les vérifie avant de décompresser quoi que ce soit.
                // (Dans une archive « solide », lire un fichier décompresse tout son bloc depuis le début.)
                let (name, size, block) = {
                    let a = r.archive();
                    let f = a.files.get(e.offset as usize).ok_or_else(|| anyhow!("entrée 7z introuvable"))?;
                    let block = a.stream_map.file_block_index.get(e.offset as usize).copied().flatten().and_then(|b| a.blocks.get(b)).map_or(0, |b| b.get_unpack_size());
                    (f.name.clone(), f.size, block)
                };
                check_size(size)?;
                if block > MAX_7Z_BLOCK {
                    bail!("bloc 7z trop volumineux à décompresser ({} Mo)", block >> 20);
                }
                r.read_file(&name).map_err(|e| anyhow!("7z : {e}"))
            }
        }
    }

    pub fn read(&self, idx: usize) -> Result<Vec<u8>> {
        if matches!(self.kind, DatKind::Zip | DatKind::SevenZ) {
            return self.read_archive(idx);
        }
        let e = &self.entries[idx];
        let mut f = open_shared(&self.path)?;
        // Les tailles viennent de l'archive : on vérifie qu'elles tiennent dans le fichier avant d'allouer.
        let flen = f.metadata()?.len();
        let room = flen.checked_sub(e.offset).ok_or_else(|| anyhow!("entrée hors de l'archive"))?;
        let fits = |n: u64| if n <= room { Ok(n as usize) } else { Err(anyhow!("entrée tronquée ou taille invalide")) };
        check_size(e.size.max(e.packed))?;
        // Capacité initiale prudente : la taille annoncée n'est pas fiable.
        let cap = (e.size as usize).min(64 << 20);
        f.seek(SeekFrom::Start(e.offset))?;
        match self.kind {
            DatKind::Zip | DatKind::SevenZ => unreachable!(),
            DatKind::Troika => {
                if e.flags == 2 {
                    let mut packed = alloc(fits(e.packed)?)?;
                    f.read_exact(&mut packed)?;
                    read_all(flate2::read::ZlibDecoder::new(&packed[..]), e.size).map_err(|e| anyhow!("zlib : {e}"))
                } else {
                    let mut out = alloc(fits(e.size)?)?;
                    f.read_exact(&mut out)?;
                    Ok(out)
                }
            }
            DatKind::Dat2 => {
                if e.flags == 0 {
                    let len = if e.size > 0 { e.size } else { e.packed };
                    let mut out = alloc(fits(len)?)?;
                    f.read_exact(&mut out)?;
                    return Ok(out);
                }
                let mut packed = alloc(fits(e.packed)?)?;
                f.read_exact(&mut packed)?;
                read_all(flate2::read::ZlibDecoder::new(&packed[..]), e.size).map_err(|e| anyhow!("zlib : {e}"))
            }
            DatKind::Dat1 => {
                let kind = if e.flags == 0 { 0x10 } else { e.flags & 0xF0 };
                match kind {
                    0x20 => {
                        let mut out = alloc(fits(e.size)?)?;
                        f.read_exact(&mut out)?;
                        Ok(out)
                    }
                    0x10 => {
                        let mut packed = alloc(fits(e.packed)?)?;
                        f.read_exact(&mut packed)?;
                        let limit = (e.size as usize).max(packed.len().saturating_mul(2)).min(MAX_ENTRY.min(usize::MAX as u64) as usize);
                        let mut out = Vec::with_capacity(cap);
                        lzss_bounded(&packed, &mut out, limit)?;
                        Ok(out)
                    }
                    0x40 => {
                        let mut raw = alloc(fits(e.packed)?)?;
                        f.read_exact(&mut raw)?;
                        let max_out = e.size as usize;
                        let mut out = Vec::with_capacity(cap);
                        let mut i = 0usize;
                        while i + 2 <= raw.len() && out.len() < max_out {
                            let b = u16::from_be_bytes([raw[i], raw[i + 1]]);
                            i += 2;
                            let (n, stored) = ((b & 0x7FFF) as usize, b & 0x8000 != 0);
                            let end = (i + n).min(raw.len());
                            if stored {
                                let take = (end - i).min(max_out - out.len());
                                out.extend_from_slice(&raw[i..i + take]);
                            } else {
                                lzss_bounded(&raw[i..end], &mut out, max_out)?;
                            }
                            i = end;
                        }
                        out.truncate(max_out);
                        Ok(out)
                    }
                    k => bail!("type de compression DAT1 inconnu ({k:#X})"),
                }
            }
        }
    }
}

/// LZSS de Fallout 1 : anneau de 4096 octets rempli d'espaces, écriture à partir de 4078,
/// octet de contrôle lu du bit de poids faible vers le fort (1 = octet brut, 0 = référence sur 2 octets).
pub fn lzss(src: &[u8], out: &mut Vec<u8>) {
    let _ = lzss_bounded(src, out, usize::MAX);
}

fn lzss_bounded(src: &[u8], out: &mut Vec<u8>, max_len: usize) -> Result<()> {
    let mut ring = [0x20u8; 4096];
    let mut r = 4078usize;
    let mut i = 0usize;
    while i < src.len() && out.len() < max_len {
        let flags = src[i];
        i += 1;
        for bit in 0..8 {
            if i >= src.len() || out.len() >= max_len {
                return Ok(());
            }
            if flags >> bit & 1 == 1 {
                let c = src[i];
                i += 1;
                out.try_reserve(1).map_err(|_| anyhow!("mémoire insuffisante pendant la décompression LZSS"))?;
                out.push(c);
                ring[r] = c;
                r = (r + 1) & 0xFFF;
            } else {
                if i + 1 >= src.len() {
                    return Ok(());
                }
                let (b1, b2) = (src[i] as usize, src[i + 1] as usize);
                i += 2;
                let off = b1 | ((b2 & 0xF0) << 4);
                let run = ((b2 & 0x0F) + 3).min(max_len - out.len());
                out.try_reserve(run).map_err(|_| anyhow!("mémoire insuffisante pendant la décompression LZSS"))?;
                for k in 0..run {
                    let c = ring[(off + k) & 0xFFF];
                    out.push(c);
                    ring[r] = c;
                    r = (r + 1) & 0xFFF;
                }
            }
        }
    }
    Ok(())
}

/// Compresseur LZSS minimal (octets bruts uniquement) : sert aux tests.
pub fn lzss_literal_only(data: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    for chunk in data.chunks(8) {
        o.push(((1u16 << chunk.len()) - 1) as u8);
        o.extend_from_slice(chunk);
    }
    o
}

/// Index Troika : nombre d'entrées, puis pour chacune longueur du nom, nom (terminé par un zéro), empreinte, type (1 brut,
/// 2 zlib, 0x400 dossier), taille, taille compressée, offset absolu.
/// * Arcanum : le nom est le chemin relatif complet (séparateur `\`), les dossiers n'ont rien de plus.
/// * Temple of Elemental Evil : le nom est celui d'un seul niveau, et chaque entrée porte trois entiers de plus (parent,
///   premier enfant, dernier enfant) qui donnent l'arborescence.
///
/// On essaie les variantes et on garde celle qui consomme exactement l'index.
fn parse_troika(idx: &[u8]) -> Result<Vec<DatEntry>> {
    for (file_extra, dir_extra) in [(0usize, 0usize), (12, 12), (0, 12)] {
        if let Some(v) = parse_troika_with(idx, file_extra, dir_extra) {
            return Ok(v);
        }
    }
    bail!("index d'archive Troika invalide")
}

fn parse_troika_with(idx: &[u8], file_extra: usize, dir_extra: usize) -> Option<Vec<DatEntry>> {
    let rd = |p: usize| -> Option<u32> { idx.get(p..p + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())) };
    let count = rd(0)? as usize;
    let mut p = 4usize;
    // (nom, type, taille, taille compressée, offset, parent)
    let mut raw: Vec<(String, u32, u32, u32, u32, i64)> = Vec::with_capacity(count.min(1_000_000));
    for _ in 0..count {
        let nl = rd(p)? as usize;
        p += 4;
        let name = idx.get(p..p.checked_add(nl)?)?;
        p += nl;
        let (_hash, ty, size, packed, offset) = (rd(p)?, rd(p + 4)?, rd(p + 8)?, rd(p + 12)?, rd(p + 16)?);
        p += 20;
        let is_dir = ty & 0x400 != 0;
        if !is_dir && ty != 1 && ty != 2 {
            return None;
        }
        let extra = if is_dir { dir_extra } else { file_extra };
        let parent = if extra >= 4 { rd(p)? as i32 as i64 } else { -1 };
        p += extra;
        raw.push((String::from_utf8_lossy(name).trim_end_matches('\0').to_string(), ty, size, packed, offset, parent));
    }
    if p != idx.len() {
        return None;
    }
    let hierarchical = file_extra > 0 || dir_extra > 0;
    let mut v = Vec::new();
    for (i, (name, ty, size, packed, offset, _)) in raw.iter().enumerate() {
        if ty & 0x400 != 0 {
            continue;
        }
        let mut full = name.clone();
        if hierarchical {
            // Remonte la chaîne des parents (garde-fou contre les cycles).
            let mut cur = raw[i].5;
            let mut depth = 0;
            while cur >= 0 && (cur as usize) < raw.len() && depth < 64 {
                full = format!("{}/{}", raw[cur as usize].0, full);
                cur = raw[cur as usize].5;
                depth += 1;
            }
        }
        let path = norm(&full);
        if !path.is_empty() {
            v.push(DatEntry { path, flags: *ty, offset: *offset as u64, size: *size as u64, packed: *packed as u64 });
        }
    }
    Some(v)
}

/// Index d'une archive ZIP : les entrées de type fichier, par numéro d'ordre (stocké dans `offset`).
fn parse_zip(path: &Path) -> Result<Vec<DatEntry>> {
    let f = open_shared(path)?;
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).map_err(|e| anyhow!("{} : archive ZIP illisible ({e})", path.display()))?;
    let mut v = Vec::with_capacity(z.len());
    for i in 0..z.len() {
        let Ok(f) = z.by_index_raw(i) else { continue };
        if f.is_dir() {
            continue;
        }
        let Ok(name) = f.name() else { continue };
        let p = norm(&name);
        if !p.is_empty() {
            v.push(DatEntry { path: p, flags: 0, offset: i as u64, size: f.size(), packed: f.compressed_size() });
        }
    }
    Ok(v)
}

/// Index d'une archive 7z : les fichiers, par numéro d'ordre (stocké dans `offset`).
fn parse_sevenz(path: &Path) -> Result<Vec<DatEntry>> {
    let f = open_shared(path).map_err(|e| anyhow!("{} : {e}", path.display()))?;
    let r = sevenz_rust2::ArchiveReader::new(f, sevenz_rust2::Password::empty()).map_err(|e| anyhow!("{} : archive 7z illisible ({e})", path.display()))?;
    let mut v = Vec::new();
    for (i, f) in r.archive().files.iter().enumerate() {
        if f.is_directory || f.is_anti_item {
            continue;
        }
        let p = norm(&f.name);
        if !p.is_empty() {
            v.push(DatEntry { path: p, flags: 0, offset: i as u64, size: f.size, packed: f.compressed_size });
        }
    }
    Ok(v)
}

fn parse_dat2(tree: &[u8], base: u64) -> Result<Vec<DatEntry>> {
    let mut p = 0usize;
    let rd32 = |p: &mut usize| -> Result<u32> {
        let b = tree.get(*p..*p + 4).ok_or_else(|| anyhow!("arbre tronqué"))?;
        *p += 4;
        Ok(u32::from_le_bytes(b.try_into().unwrap()))
    };
    let count = rd32(&mut p)? as usize;
    let mut v = Vec::with_capacity(count.min(tree.len() / 17));
    for _ in 0..count {
        let nl = rd32(&mut p)? as usize;
        let end = p.checked_add(nl).ok_or_else(|| anyhow!("arbre tronqué"))?;
        let name = tree.get(p..end).ok_or_else(|| anyhow!("arbre tronqué"))?;
        p = end;
        let comp = *tree.get(p).ok_or_else(|| anyhow!("arbre tronqué"))?;
        p += 1;
        let size = rd32(&mut p)?;
        let packed = rd32(&mut p)?;
        let offset = rd32(&mut p)?;
        let path = norm(&String::from_utf8_lossy(name));
        if !path.is_empty() {
            v.push(DatEntry { path, flags: comp as u32, offset: base + offset as u64, size: size as u64, packed: packed as u64 });
        }
    }
    Ok(v)
}

fn parse_dat1(d: &[u8]) -> Result<Vec<DatEntry>> {
    let mut p = 0usize;
    let rd32 = |p: &mut usize| -> Result<u32> {
        let b = d.get(*p..*p + 4).ok_or_else(|| anyhow!("en-tête tronqué"))?;
        *p += 4;
        Ok(u32::from_be_bytes(b.try_into().unwrap()))
    };
    let ndirs = rd32(&mut p)? as usize;
    let (a, b, c) = (rd32(&mut p)?, rd32(&mut p)?, rd32(&mut p)?);
    if ndirs == 0 || ndirs > 100_000 || a as usize > 1_000_000 || b > 0x100 || c > 0x7FFF_FFFF {
        bail!("en-tête invalide");
    }
    let mut names = Vec::with_capacity(ndirs);
    for _ in 0..ndirs {
        let l = *d.get(p).ok_or_else(|| anyhow!("tronqué"))? as usize;
        p += 1;
        let n = d.get(p..p + l).ok_or_else(|| anyhow!("tronqué"))?;
        p += l;
        names.push(String::from_utf8_lossy(n).to_string());
    }
    let mut v = Vec::new();
    for dn in &names {
        let nfiles = rd32(&mut p)? as usize;
        if p.checked_add(12).is_none_or(|e| e > d.len()) {
            bail!("tronqué");
        }
        p += 12; // allocation, taille des métadonnées, horodatage
        if nfiles > 5_000_000 {
            bail!("nombre de fichiers invalide");
        }
        let dir = if dn == "." { String::new() } else { norm(dn) };
        for _ in 0..nfiles {
            let l = *d.get(p).ok_or_else(|| anyhow!("tronqué"))? as usize;
            p += 1;
            let n = d.get(p..p + l).ok_or_else(|| anyhow!("tronqué"))?;
            p += l;
            let name = norm(&String::from_utf8_lossy(n));
            let flags = rd32(&mut p)?;
            let offset = rd32(&mut p)?;
            let size = rd32(&mut p)?;
            let packed = rd32(&mut p)?;
            if !name.is_empty() {
                let path = if dir.is_empty() { name } else { format!("{dir}/{name}") };
                v.push(DatEntry { path, flags, offset: offset as u64, size: size as u64, packed: packed as u64 });
            }
        }
    }
    Ok(v)
}

/// Écrit une archive DAT2 (tests).
pub fn write_dat2(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
    use std::io::Write;
    let mut out = Vec::new();
    let mut tree = Vec::new();
    tree.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for (name, data, compress) in files {
        let offset = out.len() as u32;
        let packed: Vec<u8> = if *compress {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        } else {
            data.to_vec()
        };
        out.extend_from_slice(&packed);
        tree.extend_from_slice(&(name.len() as u32).to_le_bytes());
        tree.extend_from_slice(name.as_bytes());
        tree.push(*compress as u8);
        tree.extend_from_slice(&(data.len() as u32).to_le_bytes());
        tree.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        tree.extend_from_slice(&offset.to_le_bytes());
    }
    let tree_size = tree.len() as u32;
    out.extend_from_slice(&tree);
    let total = out.len() as u32 + 8;
    out.extend_from_slice(&tree_size.to_le_bytes());
    out.extend_from_slice(&total.to_le_bytes());
    out
}

/// Écrit une archive DAT1 avec fichiers bruts (0x20) ou LZSS par blocs (0x40) (tests).
#[allow(clippy::type_complexity)]
pub fn write_dat1(dirs: &[(&str, Vec<(&str, Vec<u8>, bool)>)]) -> Vec<u8> {
    let mut idx = Vec::new();
    let be = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_be_bytes());
    be(&mut idx, dirs.len() as u32);
    be(&mut idx, 0x0A);
    be(&mut idx, 0);
    be(&mut idx, 0);
    for (n, _) in dirs {
        idx.push(n.len() as u8);
        idx.extend_from_slice(n.as_bytes());
    }
    // Calcul de la taille de l'index pour connaître les décalages de données.
    let mut idx_len = idx.len();
    for (_, files) in dirs {
        idx_len += 16;
        for (n, _, _) in files {
            idx_len += 1 + n.len() + 16;
        }
    }
    let mut data = Vec::new();
    let mut entries = Vec::new();
    for (_, files) in dirs {
        let mut es = Vec::new();
        for (n, content, comp) in files {
            let off = (idx_len + data.len()) as u32;
            if *comp {
                let mut packed = Vec::new();
                for chunk in content.chunks(1000) {
                    let z = lzss_literal_only(chunk);
                    packed.extend_from_slice(&(z.len() as u16).to_be_bytes());
                    packed.extend_from_slice(&z);
                }
                es.push((n.to_string(), 0x40u32, off, content.len() as u32, packed.len() as u32));
                data.extend_from_slice(&packed);
            } else {
                es.push((n.to_string(), 0x20u32, off, content.len() as u32, 0));
                data.extend_from_slice(content);
            }
        }
        entries.push(es);
    }
    for es in &entries {
        be(&mut idx, es.len() as u32);
        be(&mut idx, 0x0A);
        be(&mut idx, 0x10);
        be(&mut idx, 0);
        for (n, fl, off, size, packed) in es {
            idx.push(n.len() as u8);
            idx.extend_from_slice(n.as_bytes());
            be(&mut idx, *fl);
            be(&mut idx, *off);
            be(&mut idx, *size);
            be(&mut idx, *packed);
        }
    }
    assert_eq!(idx.len(), idx_len);
    idx.extend_from_slice(&data);
    idx
}

/// Résultat d'une extraction.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Extracted {
    /// Fichiers écrits.
    pub written: usize,
    /// Fichiers déjà présents, laissés tels quels (sauf `overwrite`).
    pub skipped: usize,
}

/// Extrait un fichier, un dossier (récursivement) ou toute une archive vers `out_dir`, en conservant l'arborescence
/// relative au dossier extrait. Un fichier existant n'est remplacé que si `overwrite` est vrai.
pub fn extract(path: &Path, out_dir: &Path, overwrite: bool) -> Result<Extracted> {
    let items: Vec<(PathBuf, PathBuf)> = match stat(path) {
        Some(Stat::File) => vec![(path.to_path_buf(), PathBuf::from(path.file_name().ok_or_else(|| anyhow!("nom de fichier invalide"))?))],
        Some(Stat::Dir) => walk(path),
        None => bail!("{} : introuvable dans l'archive", path.display()),
    };
    let mut report = Extracted::default();
    for (full, rel) in items {
        // Les noms d'entrée sont déjà nettoyés (voir `norm`) ; on vérifie quand même que rien ne sort du dossier de sortie.
        if rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
            bail!("chemin d'entrée refusé : {}", rel.display());
        }
        let dest = out_dir.join(&rel);
        if dest.exists() && !overwrite {
            report.skipped += 1;
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| anyhow!("{} : {e}", parent.display()))?;
        }
        std::fs::write(&dest, read_any(&full)?).map_err(|e| anyhow!("{} : {e}", dest.display()))?;
        report.written += 1;
    }
    Ok(report)
}
