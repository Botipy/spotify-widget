// Gdzie jest zainstalowany widget i gdzie trzyma dane. Te same miejsca co wersja Electron, żeby przesiadka była bezszwowa.
use std::{env, path::PathBuf};

fn var(name: &str) -> PathBuf {
    PathBuf::from(env::var_os(name).unwrap_or_default())
}

pub const EXE_NAME: &str = "Spotify Widget.exe";

pub fn install_dir() -> PathBuf {
    var("LOCALAPPDATA").join("Programs").join("spotify-widget")
}

pub fn installed_exe() -> PathBuf {
    install_dir().join(EXE_NAME)
}

fn same(a: &std::path::Path, b: &std::path::Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// true = to jest zainstalowana kopia (nie podgląd z folderu projektu)
pub fn is_installed() -> bool {
    env::current_exe().is_ok_and(|e| same(&e, &installed_exe()))
}

pub fn data_dir() -> PathBuf {
    if let Some(d) = env::var_os("SW_DATA_DIR") {
        return d.into();
    }
    var("APPDATA").join(if is_installed() { "spotify-widget" } else { "spotify-widget-rs" })
}

pub fn update_cache() -> PathBuf {
    var("LOCALAPPDATA").join("spotify-widget-updater")
}

/// dane WebView2 (pamięć podręczna) poza profilem wędrującym
pub fn webview_dir(data: &std::path::Path) -> PathBuf {
    if is_installed() && env::var_os("SW_DATA_DIR").is_none() {
        var("LOCALAPPDATA").join("spotify-widget").join("webview")
    } else {
        data.join("webview")
    }
}

pub fn start_menu_link() -> PathBuf {
    var("APPDATA").join(r"Microsoft\Windows\Start Menu\Programs\Spotify Widget.lnk")
}
