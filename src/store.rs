//! Stockage des préférences de l'utilisateur : une valeur par réglage.
//!
//! * Windows : base de registre, `HKEY_CURRENT_USER\SOFTWARE\FALLOUT\FalloutAVBrowser` (valeurs texte).
//! * Linux / macOS : fichier `prefs.txt` (`nom=valeur`, une ligne par réglage) dans le dossier de données de l'utilisateur
//!   (`~/.local/share/FalloutAVBrowser`, `~/Library/Application Support/FalloutAVBrowser`).
//!
//! Les structures de réglages sont écrites en JSON : un champ = une valeur ; un champ qui est lui-même une structure donne une
//! valeur par sous-champ (`conv.rate`).

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

/// Toutes les valeurs enregistrées.
pub fn get_all() -> BTreeMap<String, String> {
    imp::get_all()
}

/// Dernières valeurs connues du magasin (lues au premier accès, tenues à jour par nos écritures) : on n'écrit que ce qui change,
/// car l'enregistrement automatique repasse toutes les 30 secondes sur tous les réglages.
fn cache() -> &'static Mutex<BTreeMap<String, String>> {
    static CACHE: OnceLock<Mutex<BTreeMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(imp::get_all()))
}

/// Écrit (ou remplace) ces valeurs ; les autres, et celles qui n'ont pas changé, ne sont pas touchées.
pub fn set_many(items: &[(String, String)]) {
    let mut known = cache().lock().unwrap_or_else(|e| e.into_inner());
    let changed: Vec<(String, String)> = items.iter().filter(|(k, v)| known.get(k) != Some(v)).cloned().collect();
    if changed.is_empty() {
        return;
    }
    if imp::set_many(&changed) {
        for (k, v) in changed {
            known.insert(k, v);
        }
    }
}

/// Écrit une structure : un champ = une valeur (un champ-structure : une valeur par sous-champ).
pub fn save_struct<T: Serialize>(value: &T) {
    set_many(&to_items(value));
}

/// Les valeurs à écrire pour une structure.
pub fn to_items<T: Serialize>(value: &T) -> Vec<(String, String)> {
    let Ok(Value::Object(map)) = serde_json::to_value(value) else { return Vec::new() };
    let mut items = Vec::new();
    for (k, v) in map {
        match v {
            Value::Object(sub) => items.extend(sub.into_iter().map(|(sk, sv)| (format!("{k}.{sk}"), sv.to_string()))),
            v => items.push((k, v.to_string())),
        }
    }
    items
}

/// Relit une structure : les valeurs absentes ou illisibles gardent leur valeur par défaut. `None` si rien n'est enregistré
/// (premier lancement : l'appelant peut alors reprendre d'anciens réglages).
pub fn load_struct<T: Serialize + DeserializeOwned + Default>() -> Option<T> {
    from_items(&get_all())
}

/// Reconstruit une structure à partir de valeurs enregistrées.
pub fn from_items<T: Serialize + DeserializeOwned + Default>(stored: &BTreeMap<String, String>) -> Option<T> {
    let Ok(Value::Object(base)) = serde_json::to_value(T::default()) else { return None };
    let mut map = base;
    let mut any = false;
    for (name, text) in stored {
        let Ok(v) = serde_json::from_str::<Value>(text) else { continue };
        let before = map.clone();
        match name.split_once('.') {
            Some((k, sub)) => match map.get_mut(k) {
                Some(Value::Object(o)) => {
                    o.insert(sub.to_string(), v);
                }
                _ => continue,
            },
            None => {
                if !map.contains_key(name) {
                    continue;
                }
                map.insert(name.clone(), v);
            }
        }
        // Une valeur qui ne convient pas au type du champ est écartée.
        if serde_json::from_value::<T>(Value::Object(map.clone())).is_err() {
            map = before;
        } else {
            any = true;
        }
    }
    if !any {
        return None;
    }
    serde_json::from_value(Value::Object(map)).ok()
}

/// Efface toutes les préférences enregistrées, ainsi que les anciens fichiers `app.ron` et `window.txt` (repris au premier
/// lancement quand rien n'est enregistré : ils ressusciteraient sinon les anciens réglages).
pub fn clear() {
    imp::clear();
    cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
    if let Some(d) = eframe::storage_dir("FalloutAVBrowser") {
        let _ = std::fs::remove_file(d.join("app.ron"));
        let _ = std::fs::remove_file(d.join("window.txt"));
    }
}

/// Valeur texte simple (hors structure).
pub fn get(name: &str) -> Option<String> {
    get_all().remove(name)
}

#[cfg(windows)]
mod imp {
    use std::collections::BTreeMap;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegSetValueExW};

    const KEY: &str = r"SOFTWARE\FALLOUT\FalloutAVBrowser";

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn get_all() -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let k = wide(KEY);
        let mut h: HKEY = std::ptr::null_mut();
        // SAFETY : pointeurs valides vers des tampons qui vivent pendant les appels ; les tailles passées sont celles des tampons.
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, KEY_READ, &mut h) != 0 {
                return out;
            }
            let mut index = 0;
            let mut name = vec![0u16; 16384];
            let mut data = vec![0u8; 1 << 16];
            loop {
                let mut name_len = name.len() as u32;
                let mut data_len = data.len() as u32;
                let mut kind = 0u32;
                let r = RegEnumValueW(h, index, name.as_mut_ptr(), &mut name_len, std::ptr::null(), &mut kind, data.as_mut_ptr(), &mut data_len);
                match r {
                    0 => {
                        index += 1;
                        if kind == REG_SZ {
                            let units: Vec<u16> = data[..data_len as usize].as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).take_while(|&c| c != 0).collect();
                            out.insert(String::from_utf16_lossy(&name[..name_len as usize]), String::from_utf16_lossy(&units));
                        }
                    }
                    234 => {
                        // ERROR_MORE_DATA : agrandit le tampon et réessaie la même entrée.
                        if (data_len as usize) > data.len() && (data_len as usize) <= (4 << 20) {
                            data.resize(data_len as usize, 0);
                        } else {
                            index += 1;
                        }
                    }
                    _ => break,
                }
            }
            RegCloseKey(h);
        }
        out
    }

    pub fn clear() {
        let names: Vec<String> = get_all().into_keys().collect();
        let k = wide(KEY);
        let mut h: HKEY = std::ptr::null_mut();
        // SAFETY : voir `get_all`.
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, KEY_SET_VALUE, &mut h) != 0 {
                return;
            }
            for n in names {
                RegDeleteValueW(h, wide(&n).as_ptr());
            }
            RegCloseKey(h);
        }
    }

    pub fn set_many(items: &[(String, String)]) -> bool {
        let k = wide(KEY);
        let mut h: HKEY = std::ptr::null_mut();
        let mut ok = true;
        // SAFETY : voir `get_all`.
        unsafe {
            if RegCreateKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, std::ptr::null(), &mut h, std::ptr::null_mut()) != 0 {
                return false;
            }
            for (name, value) in items {
                let (n, v) = (wide(name), wide(value));
                if RegSetValueExW(h, n.as_ptr(), 0, REG_SZ, v.as_ptr() as *const u8, (v.len() * 2) as u32) != 0 {
                    ok = false;
                }
            }
            RegCloseKey(h);
        }
        ok
    }
}

#[cfg(not(windows))]
mod imp {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn file() -> Option<PathBuf> {
        eframe::storage_dir("FalloutAVBrowser").map(|d| d.join("prefs.txt"))
    }

    pub fn get_all() -> BTreeMap<String, String> {
        let Some(text) = file().and_then(|f| std::fs::read_to_string(f).ok()) else { return BTreeMap::new() };
        text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    pub fn clear() {
        if let Some(f) = file() {
            let _ = std::fs::remove_file(f);
        }
    }

    pub fn set_many(items: &[(String, String)]) -> bool {
        let Some(f) = file() else { return false };
        let mut all = get_all();
        for (k, v) in items {
            all.insert(k.clone(), v.clone());
        }
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let text: String = all.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        let tmp = f.with_extension("txt.tmp");
        std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &f)).is_ok()
    }
}
