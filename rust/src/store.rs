// Zapis ustawień (store.json). Osobny folder niż wersja Electron, żeby podgląd nie ruszał zainstalowanego widgetu.
use crate::paths;
use serde_json::{json, Map, Value};
use std::{env, fs, path::PathBuf, sync::Mutex};

pub struct Store {
    pub dir: PathBuf,
    data: Mutex<Value>,
}

pub const THEMES: [&str; 12] = ["liquid", "retro", "terminal", "gameboy", "neon", "vaporwave", "win98", "winamp", "glass", "y2k", "sakura", "higanbana"];

pub fn size(layout: &str) -> (f64, f64) {
    if layout == "compact" { (340.0, 112.0) } else { (300.0, 168.0) }
}

fn read(path: &std::path::Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok().filter(Value::is_object)
}

impl Store {
    pub fn open() -> Self {
        let appdata = PathBuf::from(env::var_os("APPDATA").unwrap_or_default());
        // zainstalowana wersja korzysta wprost z danych Electrona; podgląd ma własny folder
        let preview = env::var_os("SW_DATA_DIR").is_none() && !paths::is_installed();
        let dir = paths::data_dir();
        let _ = fs::create_dir_all(&dir);
        let data = read(&dir.join("store.json")).unwrap_or_else(|| {
            // Pierwsze uruchomienie: przenieś wygląd i Client ID z wersji Electron (tylko odczyt).
            // Tokenu NIE kopiujemy: Spotify rotuje refresh tokeny i wylogowałoby to tamten widget.
            let mut m = Map::new();
            if preview {
                if let Some(old) = read(&appdata.join("spotify-widget").join("store.json")) {
                    for k in ["clientId", "settings", "bounds", "pomo", "onTop", "autoUpdateOnStart"] {
                        if let Some(v) = old.get(k) {
                            m.insert(k.into(), v.clone());
                        }
                    }
                }
            }
            // podgląd staje nad (albo pod) widgetem z Electrona, żeby go nie zasłaniać
            if let Some(y) = m.get("bounds").filter(|_| preview).and_then(|b| b["y"].as_f64()) {
                m["bounds"]["y"] = json!(if y >= 190.0 { y - 190.0 } else { y + 190.0 });
            }
            Value::Object(m)
        });
        let s = Store { dir, data: Mutex::new(data) };
        s.save(&s.data.lock().unwrap());
        s
    }

    fn save(&self, v: &Value) {
        let tmp = self.dir.join("store.json.tmp");
        if fs::write(&tmp, serde_json::to_string_pretty(v).unwrap_or_default()).is_ok() {
            let _ = fs::rename(&tmp, self.dir.join("store.json"));
        }
    }

    pub fn get(&self, key: &str) -> Value {
        self.data.lock().unwrap().get(key).cloned().unwrap_or(Value::Null)
    }

    pub fn string(&self, key: &str) -> String {
        self.get(key).as_str().unwrap_or_default().to_string()
    }

    pub fn flag(&self, key: &str, default: bool) -> bool {
        self.get(key).as_bool().unwrap_or(default)
    }

    pub fn set(&self, key: &str, value: Value) {
        let mut d = self.data.lock().unwrap();
        if let Some(o) = d.as_object_mut() {
            if value.is_null() {
                o.remove(key);
            } else {
                o.insert(key.into(), value);
            }
        }
        self.save(&d);
    }

    pub fn settings(&self) -> Value {
        let mut s = json!({ "theme": "liquid", "layout": "standard", "lang": "en", "lyrics": false });
        if let Some(o) = self.get("settings").as_object() {
            for (k, v) in o {
                s[k] = v.clone();
            }
        }
        s
    }

    pub fn lang(&self) -> String {
        self.settings()["lang"].as_str().unwrap_or("en").to_string()
    }
}
