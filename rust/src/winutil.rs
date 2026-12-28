// Drobne wywołania Windows: DPAPI, otwieranie linków, autostart, obszar roboczy, jedna instancja, ikona w zasobniku.
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};
use windows::{
    core::{w, Interface, PCWSTR, PWSTR},
    Win32::{
        Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, HLOCAL, HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL},
        Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB},
        System::{
            LibraryLoader::GetModuleHandleW,
            Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED},
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
            Registry::*,
            Threading::{CreateMutexW, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE},
        },
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON},
            Shell::{ShellExecuteW, SHGetKnownFolderPath, FOLDERID_Desktop, IShellLinkW, ShellLink, KF_FLAG_DEFAULT, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW},
            WindowsAndMessaging::*,
        },
    },
};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

/// czy główny przycisk myszy jest wciśnięty (uwzględnia zamienione przyciski)
pub fn primary_button_down() -> bool {
    unsafe {
        let key = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON };
        (GetAsyncKeyState(key.0 as i32) as u16 & 0x8000) != 0
    }
}

pub fn open_external(target: &str) {
    #[cfg(feature = "mock")]
    if let Ok(log) = std::env::var("SW_OPEN_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
            let _ = writeln!(f, "{target}");
        }
        return;
    }
    let t = wide(target);
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(t.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

fn crypt(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if protect {
            CryptProtectData(&input, None, None, None, None, 0, &mut out).ok()?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, 0, &mut out).ok()?;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        Some(v)
    }
}
pub fn protect(d: &[u8]) -> Option<Vec<u8>> { crypt(d, true) }
pub fn unprotect(d: &[u8]) -> Option<Vec<u8>> { crypt(d, false) }

// ---------- rejestr i autostart ----------
pub fn reg_set_string(key: &str, name: &str, value: &str) {
    let (k, n, v) = (wide(key), wide(name), wide(value));
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), REG_SZ.0, Some(v.as_ptr().cast()), (v.len() * 2) as u32);
    }
}

pub fn reg_set_dword(key: &str, name: &str, value: u32) {
    let (k, n) = (wide(key), wide(name));
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), REG_DWORD.0, Some((&value as *const u32).cast()), 4);
    }
}

pub fn reg_delete_key(key: &str) {
    let k = wide(key);
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
    }
}

/// (nazwa, wartość) tekstowe z klucza
fn reg_values(key: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let k = wide(key);
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), None, KEY_READ, &mut h).is_err() {
            return out;
        }
        for i in 0.. {
            let (mut name, mut data) = ([0u16; 512], [0u8; 4096]);
            let (mut nlen, mut dlen, mut kind) = (name.len() as u32, data.len() as u32, 0u32);
            if RegEnumValueW(h, i, Some(PWSTR(name.as_mut_ptr())), &mut nlen, None, Some(&mut kind), Some(data.as_mut_ptr()), Some(&mut dlen)).is_err() {
                break;
            }
            if kind == REG_SZ.0 || kind == REG_EXPAND_SZ.0 {
                let u: Vec<u16> = data[..dlen as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                out.push((String::from_utf16_lossy(&name[..nlen as usize]), String::from_utf16_lossy(&u).trim_end_matches('\0').to_string()));
            }
        }
        let _ = RegCloseKey(h);
    }
    out
}

/// Wpisy autostartu wskazujące na ten exe (Electron nazywał je po swojemu, więc szukamy po ścieżce).
fn autostart_names(key: &str, exe: &Path) -> Vec<String> {
    let exe = exe.to_string_lossy().to_lowercase();
    reg_values(key).into_iter().filter(|(_, v)| v.to_lowercase().contains(&exe)).map(|(n, _)| n).collect()
}

pub fn autostart(key: &str, exe: &Path) -> bool {
    !autostart_names(key, exe).is_empty()
}

pub fn autostart_remove(key: &str, exe: &Path) {
    let k = wide(key);
    for name in autostart_names(key, exe) {
        let n = wide(&name);
        unsafe {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()));
        }
    }
}

pub fn set_autostart(key: &str, exe: &Path, on: bool) {
    autostart_remove(key, exe);
    if on {
        reg_set_string(key, "electron.app.Spotify Widget", &format!("\"{}\"", exe.display()));
    }
}

// ---------- instalator ----------
/// Czeka, aż programy uruchomione z folderu instalacji się zamkną, a potem je kończy. Siebie nie rusza.
pub fn stop_processes_in(dir: &Path, wait: Duration) {
    let prefix = format!("{}\\", dir.to_string_lossy().to_lowercase());
    let running = || {
        let mut found = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snap, &mut e).is_ok();
            while more {
                if e.th32ProcessID != std::process::id() {
                    if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, e.th32ProcessID) {
                        let mut buf = [0u16; 1024];
                        let mut len = buf.len() as u32;
                        if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok()
                            && String::from_utf16_lossy(&buf[..len as usize]).to_lowercase().starts_with(&prefix)
                        {
                            found.push(h);
                        } else {
                            let _ = CloseHandle(h);
                        }
                    }
                }
                more = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        found
    };
    let deadline = Instant::now() + wait;
    loop {
        let found = running();
        let last = Instant::now() >= deadline;
        let empty = found.is_empty();
        for h in found {
            unsafe {
                if last {
                    let _ = TerminateProcess(h, 0);
                    WaitForSingleObject(h, 3000);
                }
                let _ = CloseHandle(h);
            }
        }
        if empty || last {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

pub fn create_shortcut(link: &Path, target: &Path) {
    let (l, t) = (wide(&link.to_string_lossy()), wide(&target.to_string_lossy()));
    let work = wide(&target.parent().unwrap_or(target).to_string_lossy());
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let made: windows::core::Result<()> = (|| {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell.SetPath(PCWSTR(t.as_ptr()))?;
            shell.SetWorkingDirectory(PCWSTR(work.as_ptr()))?;
            shell.cast::<IPersistFile>()?.Save(PCWSTR(l.as_ptr()), true)
        })();
        let _ = made;
    }
}

pub fn desktop_dir() -> Option<PathBuf> {
    #[cfg(feature = "mock")]
    if let Ok(d) = std::env::var("SW_DESKTOP") {
        return Some(d.into());
    }
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0.cast()));
        s.map(PathBuf::from)
    }
}

pub fn delete_after_exit(exe: &Path, dir: &Path) {
    use std::os::windows::process::CommandExt;
    let script = format!("ping 127.0.0.1 -n 3 >nul & del /f /q \"{}\" & rmdir \"{}\"", exe.display(), dir.display());
    let _ = std::process::Command::new("cmd").raw_arg(format!("/d /s /c \"{script}\"")).current_dir(std::env::temp_dir()).creation_flags(0x0800_0000).spawn();
}

pub fn message(text: &str) {
    let t = wide(text);
    unsafe {
        MessageBoxW(None, PCWSTR(t.as_ptr()), w!("Spotify Widget"), MB_OK | MB_ICONERROR);
    }
}

/// Obszar roboczy (bez paska zadań) monitora przy punkcie, w pikselach: (x, y, w, h). None gdy punkt poza ekranami i !nearest.
pub fn work_area(x: i32, y: i32, nearest: bool) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let m = MonitorFromPoint(POINT { x, y }, if nearest { MONITOR_DEFAULTTONEAREST } else { MONITOR_DEFAULTTONULL });
        if m.is_invalid() {
            return None;
        }
        let mut i = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(m, &mut i).as_bool() {
            return None;
        }
        let r = i.rcWork;
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }
}

pub fn primary_area() -> (i32, i32, i32, i32) {
    work_area(0, 0, true).unwrap_or((0, 0, 1920, 1040))
}

// ---------- jedna instancja + zasobnik ----------
const CLASS: PCWSTR = w!("SpotifyWidgetRsTray");
const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW_EXISTING: u32 = WM_APP + 2;

/// false = widget z tym folderem danych już działa (poprosiliśmy go o pokazanie się)
pub fn single_instance(key: &str) -> bool {
    let name = wide(&format!("Local\\SpotifyWidgetRS-{}", key.replace('\\', "/")));
    unsafe {
        let m = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
        if m.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS {
            let title = wide(key);
            if let Ok(h) = FindWindowW(CLASS, PCWSTR(title.as_ptr())) {
                let _ = PostMessageW(Some(h), WM_SHOW_EXISTING, WPARAM(0), LPARAM(0));
            }
            return false;
        }
    }
    true
}

pub struct MenuItem {
    pub id: usize, // 0 = separator
    pub label: String,
    pub checked: bool,
    pub enabled: bool,
}

pub enum TrayEvent { Click, Menu(usize), Show }

struct TrayHooks {
    items: Box<dyn Fn() -> Vec<MenuItem> + Send + Sync>,
    on: Box<dyn Fn(TrayEvent) + Send + Sync>,
}
static HOOKS: OnceLock<TrayHooks> = OnceLock::new();
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

unsafe fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut d = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    let inst = GetModuleHandleW(None).unwrap_or_default();
    d.hIcon = LoadImageW(Some(inst.into()), PCWSTR(1 as *const u16), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_DEFAULTCOLOR)
        .map(|h| HICON(h.0))
        .unwrap_or_default();
    for (i, c) in "Spotify Widget".encode_utf16().enumerate() {
        d.szTip[i] = c;
    }
    d
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(h) = HOOKS.get() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    if Some(&msg) == TASKBAR_CREATED.get() {
        let _ = Shell_NotifyIconW(NIM_ADD, &icon_data(hwnd)); // Eksplorator się zrestartował
    }
    if msg == WM_SHOW_EXISTING {
        (h.on)(TrayEvent::Show);
    } else if msg == WM_TRAY {
        match lp.0 as u32 {
            WM_LBUTTONUP => (h.on)(TrayEvent::Click),
            WM_RBUTTONUP => {
                let Ok(menu) = CreatePopupMenu() else { return LRESULT(0) };
                for it in (h.items)() {
                    if it.id == 0 {
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                        continue;
                    }
                    let mut f = MF_STRING;
                    if it.checked { f |= MF_CHECKED; }
                    if !it.enabled { f |= MF_GRAYED; }
                    let label = wide(&it.label.replace('&', "&&")); // inaczej Windows zjada znak &
                    let _ = AppendMenuW(menu, f, it.id, PCWSTR(label.as_ptr()));
                }
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let _ = SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
                let _ = DestroyMenu(menu);
                if cmd.0 != 0 {
                    (h.on)(TrayEvent::Menu(cmd.0 as usize));
                }
            }
            _ => {}
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

pub struct Tray(HWND);

impl Tray {
    /// Musi być wywołane z wątku z pętlą komunikatów (główny).
    pub fn new(key: &str, items: impl Fn() -> Vec<MenuItem> + Send + Sync + 'static, on: impl Fn(TrayEvent) + Send + Sync + 'static) -> Option<Tray> {
        let _ = HOOKS.set(TrayHooks { items: Box::new(items), on: Box::new(on) });
        unsafe {
            let inst = GetModuleHandleW(None).ok()?;
            let class = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.into(), lpszClassName: CLASS, ..Default::default() };
            RegisterClassW(&class);
            let title = wide(key);
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, PCWSTR(title.as_ptr()), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(inst.into()), None).ok()?;
            let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            let _ = Shell_NotifyIconW(NIM_ADD, &icon_data(hwnd));
            Some(Tray(hwnd))
        }
    }

    pub fn remove(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(self.0));
        }
    }
}
