// Ten sam exe jest instalatorem. Uruchomiony jako "...Setup....exe" albo z /S --updated (tak wywołuje go updater Electrona
// i nasz) instaluje się w miejsce starej wersji, zachowując dane, skróty i autostart.
use crate::{paths, winutil};
use std::{env, fs, path::Path, process::Command, thread, time::Duration};

/// Ten sam klucz, którego używał instalator NSIS (z appId), żeby w "Aplikacje" był jeden wpis.
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\b58efba1-d889-5580-9e75-c18a44cae40c";

/// Pliki starej wersji Electron. Usuwamy tylko te, po nazwie: nic innego z folderu nie znika.
const OLD_DIRS: [&str; 2] = ["locales", "resources"];
const OLD_FILES: [&str; 17] = [
    "chrome_100_percent.pak", "chrome_200_percent.pak", "d3dcompiler_47.dll", "dxcompiler.dll", "dxil.dll", "electron_wer.dll", "ffmpeg.dll",
    "icudtl.dat", "LICENSE.electron.txt", "LICENSES.chromium.html", "resources.pak", "snapshot_blob.bin", "Uninstall Spotify Widget.exe",
    "v8_context_snapshot.bin", "vk_swiftshader.dll", "vk_swiftshader_icd.json", "vulkan-1.dll",
];

pub enum Mode {
    Install { silent: bool, run: bool },
    Uninstall,
}

pub fn mode() -> Option<Mode> {
    let args: Vec<String> = env::args().skip(1).map(|a| a.to_lowercase()).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    if has("--uninstall") {
        return Some(Mode::Uninstall);
    }
    let setup_name = env::current_exe().ok().and_then(|e| e.file_stem().map(|s| s.to_string_lossy().to_lowercase().contains("setup"))).unwrap_or(false);
    let silent = has("/s");
    (silent || has("--updated") || setup_name).then_some(Mode::Install { silent, run: !silent || has("--force-run") })
}

/// W kompilacji testowej instalator odmawia działania poza piaskownicą, żeby test nigdy nie ruszył prawdziwej instalacji.
fn sandbox_ok() -> bool {
    #[cfg(feature = "mock")]
    return paths::install_dir().to_string_lossy().contains("scratchpad") && env::var("SW_REG_PREFIX").is_ok();
    #[cfg(not(feature = "mock"))]
    true
}

fn reg_path(path: &str) -> String {
    #[cfg(feature = "mock")]
    if let Ok(p) = env::var("SW_REG_PREFIX") {
        return format!("{p}\\{path}");
    }
    path.to_string()
}

pub fn run_key() -> String {
    reg_path(r"Software\Microsoft\Windows\CurrentVersion\Run")
}

fn register(exe: &Path) {
    let key = reg_path(UNINSTALL_KEY);
    let exe_s = exe.display().to_string();
    let version = env!("CARGO_PKG_VERSION");
    for (name, value) in [
        ("DisplayName", format!("Spotify Widget {version}")),
        ("DisplayVersion", version.to_string()),
        ("Publisher", "Botipy".to_string()),
        ("DisplayIcon", format!("{exe_s},0")),
        ("UninstallString", format!("\"{exe_s}\" --uninstall")),
        ("QuietUninstallString", format!("\"{exe_s}\" --uninstall /S")),
    ] {
        winutil::reg_set_string(&key, name, &value);
    }
    winutil::reg_set_dword(&key, "NoModify", 1);
    winutil::reg_set_dword(&key, "NoRepair", 1);
    winutil::reg_set_dword(&key, "EstimatedSize", fs::metadata(exe).map(|m| (m.len() / 1024) as u32).unwrap_or(0));
}

fn copy_self(dir: &Path) -> std::io::Result<()> {
    let target = paths::installed_exe();
    let tmp = dir.join("Spotify Widget.new");
    fs::copy(env::current_exe()?, &tmp)?;
    let mut last = Ok(());
    for _ in 0..40 {
        last = fs::rename(&tmp, &target);
        if last.is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(250)); // stary proces jeszcze zwalnia plik
    }
    last
}

pub fn install(silent: bool, run: bool) {
    if !sandbox_ok() {
        return;
    }
    // bez WebView2 nowy widget nie ruszy: wtedy nie dotykamy starej instalacji
    if wry::webview_version().is_err() {
        winutil::message("Microsoft Edge WebView2 Runtime is required / Wymagany jest Microsoft Edge WebView2 Runtime:\nhttps://developer.microsoft.com/microsoft-edge/webview2/");
        return;
    }
    let dir = paths::install_dir();
    let exe = paths::installed_exe();
    let fresh = !exe.exists();
    winutil::stop_processes_in(&dir, Duration::from_secs(8));
    let result = fs::create_dir_all(&dir).and_then(|_| copy_self(&dir));
    if let Err(e) = result {
        if !silent {
            winutil::message(&format!("Installation failed / Instalacja nie powiodła się:\n{e}"));
        }
        return;
    }
    // dopiero gdy nowy exe jest na miejscu, sprzątamy po Electronie
    if dir.join("resources").join("app.asar").exists() {
        for d in OLD_DIRS {
            let _ = fs::remove_dir_all(dir.join(d));
        }
        for f in OLD_FILES {
            let _ = fs::remove_file(dir.join(f));
        }
    }
    register(&exe);
    let menu = paths::start_menu_link();
    if !menu.exists() {
        winutil::create_shortcut(&menu, &exe);
    }
    if fresh {
        if let Some(desktop) = winutil::desktop_dir() {
            winutil::create_shortcut(&desktop.join("Spotify Widget.lnk"), &exe);
        }
    }
    if run {
        let _ = Command::new(&exe).current_dir(&dir).spawn();
    }
}

/// Usuwa program, skróty i autostart. Dane (%APPDATA%) zostają, tak jak w poprzedniej wersji.
pub fn uninstall() {
    if !sandbox_ok() {
        return;
    }
    let dir = paths::install_dir();
    let exe = paths::installed_exe();
    winutil::stop_processes_in(&dir, Duration::from_secs(1));
    winutil::autostart_remove(&run_key(), &exe);
    let _ = fs::remove_file(paths::start_menu_link());
    if let Some(desktop) = winutil::desktop_dir() {
        let _ = fs::remove_file(desktop.join("Spotify Widget.lnk"));
    }
    winutil::reg_delete_key(&reg_path(UNINSTALL_KEY));
    let _ = fs::remove_dir_all(paths::update_cache());
    // działający exe nie może usunąć sam siebie: robi to cmd chwilę po naszym wyjściu (rmdir tylko pustego folderu)
    winutil::delete_after_exit(&exe, &dir);
}
