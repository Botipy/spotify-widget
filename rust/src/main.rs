// Spotify Widget w Rust: okna (WebView2), polecenia z interfejsu, zasobnik. Interfejs HTML/CSS z ../renderer.
#![cfg_attr(not(feature = "mock"), windows_subsystem = "windows")]

mod i18n;
mod install;
mod lyrics;
mod migrate;
mod paths;
mod pomo;
mod spotify;
mod store;
mod update;
mod winutil;

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

use serde_json::{json, Value};
use spotify::Spotify;
use std::{
    borrow::Cow,
    path::PathBuf,
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use store::{size, Store, THEMES};
use tao::{
    dpi::{LogicalSize, PhysicalPosition},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    platform::windows::{IconExtWindows, WindowBuilderExtWindows},
    window::{Icon, Theme, Window, WindowBuilder},
};
use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2Settings3, ICoreWebView2Settings6};
use windows_core::Interface;
use wry::{
    http::{header::CONTENT_TYPE, Request, Response},
    PageLoadEvent, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const ORIGIN: &str = "http://app.localhost/";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Which { Main, Settings }

enum Ui {
    Reply(Which, u64, Value),
    Emit(&'static str, Value),
    Loaded(Which),
    OpenSettings,
    Toggle,
    Show,
    Hide,
    Resize,
    OnTop(bool),
    Drag,
    Retitle,
    Quit,
}

struct App {
    sp: Spotify,
    pomo: Mutex<pomo::Pomo>,
    lyrics: lyrics::Cache,
    ui: Mutex<EventLoopProxy<Ui>>,
    installed: bool,
    /// pobrana i sprawdzona aktualizacja czekająca na instalację
    update_ready: Mutex<Option<PathBuf>>,
    updating: AtomicBool,
}

impl App {
    fn send(&self, e: Ui) {
        let _ = self.ui.lock().unwrap().send_event(e);
    }
    fn store(&self) -> &Store {
        &self.sp.store
    }
    fn tr(&self, key: &str) -> &'static str {
        i18n::t(&self.store().lang(), key)
    }

    fn say(&self, key: &str, version: &str, suffix: &str) {
        self.send(Ui::Emit("update:status", json!(format!("{}{suffix}", self.tr(key).replace("{v}", version)))));
    }

    /// Sprawdza, pobiera i (przy starcie) instaluje. false = brak sieci, warto ponowić.
    fn update_cycle(self: &Arc<Self>, manual: bool, startup: bool) -> bool {
        if self.updating.swap(true, Ordering::SeqCst) {
            return true;
        }
        let ok = self.update_steps(manual, startup);
        self.updating.store(false, Ordering::SeqCst);
        ok
    }

    fn update_steps(self: &Arc<Self>, manual: bool, startup: bool) -> bool {
        let release = match update::check(VERSION) {
            Ok(Some(r)) => r,
            Ok(None) => {
                // pobrany wcześniej instalator nie jest już potrzebny
                let _ = std::fs::remove_dir_all(paths::update_cache());
                if manual {
                    self.say("updLatest", VERSION, "");
                }
                return true;
            }
            Err(()) => {
                if manual {
                    self.say("updCheckFail", "", "");
                }
                return false;
            }
        };
        let v = release.version.clone();
        self.say("updDownloading", &v, "");
        let Ok(file) = update::download(&release, |p| self.say("updDownloading", &v, &format!(" {p}%"))) else {
            self.say("updCheckFail", "", "");
            return false;
        };
        *self.update_ready.lock().unwrap() = Some(file);
        // bezpiecznik przed pętlą restartów: tej samej wersji nie instalujemy automatycznie częściej niż co 15 min
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        let last = self.store().get("autoInstall");
        let recent = last["version"] == v.as_str() && now.saturating_sub(last["at"].as_u64().unwrap_or(0)) < 15 * 60 * 1000;
        if startup && !recent && self.store().flag("autoUpdateOnStart", true) {
            self.store().set("autoInstall", json!({ "version": v, "at": now }));
            self.say("updInstalling", &v, "");
            thread::sleep(Duration::from_millis(2500)); // chwila, żeby komunikat był widoczny
            self.install_ready();
        } else {
            self.say("updReady", &v, "");
        }
        true
    }

    fn install_ready(&self) -> bool {
        let Some(file) = self.update_ready.lock().unwrap().take() else { return false };
        if update::run_installer(&file, true) {
            self.send(Ui::Quit);
            return true;
        }
        false
    }

    fn autostart(&self) -> bool {
        winutil::autostart(&install::run_key(), &paths::installed_exe())
    }

    fn pomo_settings(&self) -> Value {
        pomo::settings(&self.store().get("pomo"))
    }

    fn pomo_state(&self) -> Value {
        let s = self.pomo_settings();
        self.pomo.lock().unwrap().state(&s, Instant::now())
    }

    /// dźwięk, muzyka i odświeżenie okien po zmianie stanu timera
    fn pomo_apply(self: &Arc<Self>, fx: pomo::Effects) {
        let s = self.pomo_settings();
        if let Some(kind) = fx.sound.filter(|_| s["sound"] == true) {
            self.send(Ui::Emit("pomo:sound", json!(kind)));
        }
        if fx.broadcast {
            self.send(Ui::Emit("pomo:state", self.pomo_state()));
        }
        if s["music"] == true && !fx.music.is_empty() {
            let app = self.clone();
            thread::spawn(move || {
                if !app.sp.has_tokens() {
                    return;
                }
                for m in fx.music {
                    match m {
                        pomo::Music::Pause => { app.sp.api("PUT", "/me/player/pause", None); }
                        pomo::Music::Resume => { app.sp.api("PUT", "/me/player/play", None); }
                        pomo::Music::Play => {
                            let uri = s["musicUri"].as_str().filter(|u| !u.is_empty()).unwrap_or("spotify:playlist:37i9dQZF1DWT5lkChsPmpy");
                            let body = json!({ "context_uri": uri });
                            let r = app.sp.api("PUT", "/me/player/play", Some(&body));
                            if r.status == 404 {
                                let d = app.sp.api("GET", "/me/player/devices", None);
                                if let Some(dev) = d.data["devices"][0]["id"].as_str() {
                                    app.sp.api("PUT", &format!("/me/player/play?device_id={}", spotify::encode(dev)), Some(&body));
                                }
                            }
                        }
                    }
                }
            });
        }
    }

    fn pomo_command(self: &Arc<Self>, cmd: &str, arg: &str) {
        let s = self.pomo_settings();
        let fx = self.pomo.lock().unwrap().command(cmd, arg, &s, Instant::now());
        self.pomo_apply(fx);
    }

    fn set_settings(&self, patch: &Value) -> Value {
        let cur = self.store().settings();
        let mut next = cur.clone();
        if let Some(t) = patch["theme"].as_str().filter(|t| THEMES.contains(t)) { next["theme"] = json!(t); }
        if let Some(l) = patch["layout"].as_str().filter(|l| ["standard", "compact"].contains(l)) { next["layout"] = json!(l); }
        if let Some(l) = patch["lang"].as_str().filter(|l| ["en", "pl"].contains(l)) { next["lang"] = json!(l); }
        if let Some(b) = patch["lyrics"].as_bool() { next["lyrics"] = json!(b); }
        self.store().set("settings", next.clone());
        if next["layout"] != cur["layout"] { self.send(Ui::Resize); }
        if next["lang"] != cur["lang"] { self.send(Ui::Retitle); }
        self.send(Ui::Emit("settings:changed", next.clone()));
        next
    }

    fn logout(&self) {
        self.sp.logout();
        self.send(Ui::Emit("auth:loggedOut", Value::Null));
    }

    /// Wywoływane w osobnym wątku (może czekać na sieć).
    fn handle(self: &Arc<Self>, cmd: &str, a: &[Value]) -> Value {
        let arg = |i: usize| a.get(i).cloned().unwrap_or(Value::Null);
        let text = |i: usize| a.get(i).and_then(Value::as_str).unwrap_or("").to_string();
        match cmd {
            "settings:get" => self.store().settings(),
            "settings:set" => self.set_settings(&arg(0)),
            "settings:open" => { self.send(Ui::OpenSettings); Value::Null }
            "lyrics:get" => lyrics::handle(&self.sp, &self.lyrics, &arg(0)),
            "app:get" => json!({
                "version": VERSION,
                // podgląd z folderu projektu: bez autostartu i aktualizacji
                "canOpenAtLogin": self.installed,
                "canUpdate": self.installed,
                "onTop": self.store().flag("onTop", true),
                "openAtLogin": self.installed && self.autostart(),
                "autoUpdateOnStart": self.store().flag("autoUpdateOnStart", true),
                "updateReady": self.update_ready.lock().unwrap().is_some(),
                "loggedIn": self.sp.has_tokens(),
            }),
            "app:set" => {
                let v = arg(1).as_bool().unwrap_or(false);
                match text(0).as_str() {
                    "onTop" => { self.store().set("onTop", json!(v)); self.send(Ui::OnTop(v)); }
                    "openAtLogin" if self.installed => winutil::set_autostart(&install::run_key(), &paths::installed_exe(), v),
                    "autoUpdateOnStart" if self.installed => self.store().set("autoUpdateOnStart", json!(v)),
                    _ => return json!(false),
                }
                json!(true)
            }
            "app:checkUpdates" if !self.installed => json!({ "ok": false, "error": self.tr("packagedOnly") }),
            "app:checkUpdates" => { self.update_cycle(true, false); json!({ "ok": true }) }
            "app:installUpdate" => json!(self.install_ready()),
            "app:logout" => { self.logout(); json!(true) }
            "pomo:get" => self.pomo_state(),
            "pomo:cmd" => { self.pomo_command(&text(0), &text(1)); self.pomo_state() }
            "pomo:set" => {
                let cur = self.pomo_settings();
                let next = pomo::patch(&cur, &arg(0));
                self.store().set("pomo", next.clone());
                if cur["enabled"] == true && next["enabled"] != true {
                    self.pomo_command("disable", "");
                }
                let st = self.pomo_state();
                self.send(Ui::Emit("pomo:state", st.clone()));
                st
            }
            "pomo:suggest" => Value::Array(["Deep Focus", "Lo-Fi Beats", "Peaceful Piano"].iter().filter_map(|n| self.sp.find_playlist(n)).collect()),
            "win:hide" => { self.send(Ui::Hide); Value::Null }
            "win:quit" => { self.send(Ui::Quit); Value::Null }
            "win:openUrl" => {
                let url = text(0);
                if url.starts_with("https://") { winutil::open_external(&url); }
                Value::Null
            }
            _ => self.sp.handle(cmd, a),
        }
    }
}

struct View {
    web: WebView,
    window: Window,
}

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// most window.sp jako pierwszy skrypt strony
fn with_bridge(html: &[u8]) -> Cow<'static, [u8]> {
    String::from_utf8_lossy(html).replacen("<head>", "<head><script src=\"/bridge.js\"></script>", 1).into_bytes().into()
}

fn serve(request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let path = request.uri().path();
    let path = if path == "/favicon.ico" { "/assets/icon.ico" } else { path };
    let body = if path == "/bridge.js" {
        Some(Cow::Borrowed(include_bytes!("bridge.js").as_slice()))
    } else {
        asset(path).map(|b| if path.ends_with(".html") { with_bridge(b) } else { Cow::Borrowed(b) })
    };
    match body {
        Some(body) => Response::builder().header(CONTENT_TYPE, mime(path)).body(body),
        None => Response::builder().status(404).body(Cow::Borrowed(&b""[..])),
    }
    .expect("odpowiedź")
}

fn browser_args() -> String {
    // jak backgroundThrottling:false w Electronie + dźwięki Pomodoro bez kliknięcia
    #[allow(unused_mut)]
    let mut args = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required --disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows".to_string();
    #[cfg(feature = "mock")]
    if let Ok(port) = std::env::var("SW_DEBUG_PORT") {
        args += &format!(" --remote-debugging-port={port}");
    }
    args
}

fn build_web(app: &Arc<App>, ctx: &mut WebContext, window: &Window, which: Which, page: &str) -> wry::Result<WebView> {
    let ipc_app = app.clone();
    let load_app = app.clone();
    let transparent = which == Which::Main;
    let web = WebViewBuilder::new_with_web_context(ctx)
        .with_transparent(transparent)
        .with_background_color(if transparent { (0, 0, 0, 0) } else { (12, 9, 22, 255) })
        .with_custom_protocol("app".into(), |_, req| serve(req))
        .with_additional_browser_args(browser_args())
        .with_hotkeys_zoom(false)
        .with_navigation_handler(|url| url.starts_with(ORIGIN) || url == "about:blank")
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_on_page_load_handler(move |e, url| {
            if matches!(e, PageLoadEvent::Finished) && url.starts_with(ORIGIN) {
                load_app.send(Ui::Loaded(which));
            }
        })
        .with_ipc_handler(move |req: Request<String>| {
            if !req.uri().to_string().starts_with(ORIGIN) {
                return;
            }
            let Ok(msg) = serde_json::from_str::<Value>(req.body()) else { return };
            let (Some(id), Some(cmd)) = (msg["id"].as_u64(), msg["cmd"].as_str().map(str::to_string)) else { return };
            if cmd == "win:drag" {
                if which == Which::Main {
                    ipc_app.send(Ui::Drag); // od razu na wątku okna, dopóki przycisk myszy jest wciśnięty
                }
                return;
            }
            let args = msg["args"].as_array().cloned().unwrap_or_default();
            let app = ipc_app.clone();
            thread::spawn(move || {
                let out = app.handle(&cmd, &args);
                app.send(Ui::Reply(which, id, out));
            });
        })
        .build(window)?;
    unsafe {
        // bez menu kontekstowego, skrótów przeglądarki i paska stanu
        if let Ok(s) = web.controller().CoreWebView2().and_then(|c| c.Settings()) {
            let _ = s.SetAreDefaultContextMenusEnabled(false);
            let _ = s.SetIsZoomControlEnabled(false);
            let _ = s.SetIsStatusBarEnabled(false);
            if let Ok(s3) = s.cast::<ICoreWebView2Settings3>() { let _ = s3.SetAreBrowserAcceleratorKeysEnabled(false); }
            if let Ok(s6) = s.cast::<ICoreWebView2Settings6>() { let _ = s6.SetIsSwipeNavigationEnabled(false); }
        }
    }
    web.load_url(&format!("{ORIGIN}{page}"))?;
    Ok(web)
}

fn app_icon() -> Option<Icon> {
    Icon::from_resource(1, None).ok()
}

/// zapisana pozycja (w pikselach logicznych, jak w Electronie) albo prawy dolny róg
fn start_position(store: &Store, window: &Window) -> PhysicalPosition<i32> {
    let scale = window.scale_factor();
    let (w, h) = size(store.settings()["layout"].as_str().unwrap_or(""));
    let (w, h) = ((w * scale) as i32, (h * scale) as i32);
    let b = store.get("bounds");
    if let (Some(x), Some(y)) = (b["x"].as_f64(), b["y"].as_f64()) {
        let (x, y) = ((x * scale).round() as i32, (y * scale).round() as i32);
        if winutil::work_area(x + 20, y + 20, false).is_some() {
            return PhysicalPosition::new(x, y);
        }
    }
    let (ax, ay, aw, ah) = winutil::primary_area();
    let m = (20.0 * scale) as i32;
    PhysicalPosition::new(ax + aw - w - m, ay + ah - h - m)
}

fn store_position(app: &App, window: &Window) {
    if let Ok(p) = window.outer_position() {
        let s = window.scale_factor();
        app.store().set("bounds", json!({ "x": (p.x as f64 / s).round() as i64, "y": (p.y as f64 / s).round() as i64 }));
    }
}

fn apply_layout(store: &Store, window: &Window) {
    let (w, h) = size(store.settings()["layout"].as_str().unwrap_or(""));
    let scale = window.scale_factor();
    let (pw, ph) = ((w * scale) as i32, (h * scale) as i32);
    if let Ok(p) = window.outer_position() {
        if let Some((ax, ay, aw, ah)) = winutil::work_area(p.x, p.y, true) {
            // nie wychodź poza ekran
            window.set_outer_position(PhysicalPosition::new(p.x.min(ax + aw - pw).max(ax), p.y.min(ay + ah - ph).max(ay)));
        }
    }
    window.set_inner_size(LogicalSize::new(w, h));
}

fn open_settings(app: &Arc<App>, ctx: &mut WebContext, target: &EventLoopWindowTarget<Ui>) -> Option<View> {
    let window = WindowBuilder::new()
        .with_title(app.tr("settingsTitle"))
        .with_inner_size(LogicalSize::new(1020.0, 760.0))
        .with_min_inner_size(LogicalSize::new(820.0, 520.0))
        .with_theme(Some(Theme::Dark))
        .with_window_icon(app_icon())
        .with_visible(false)
        .build(target)
        .ok()?;
    let web = build_web(app, ctx, &window, Which::Settings, "renderer/settings.html").ok()?;
    Some(View { web, window })
}

fn main() {
    match install::mode() {
        Some(install::Mode::Install { silent, run }) => return install::install(silent, run),
        Some(install::Mode::Uninstall) => return install::uninstall(),
        None => {}
    }
    let store = Arc::new(Store::open());
    let key = store.dir.to_string_lossy().to_lowercase();
    if !winutil::single_instance(&key) {
        return;
    }
    let event_loop = EventLoopBuilder::<Ui>::with_user_event().build();
    let scale_env = std::env::var("SW_POMO_SCALE").ok().and_then(|v| v.parse().ok()).filter(|v: &f64| *v > 0.0).unwrap_or(1.0);
    let app = Arc::new(App {
        sp: Spotify::new(store.clone()),
        pomo: Mutex::new(pomo::Pomo::new(scale_env)),
        lyrics: Default::default(),
        ui: Mutex::new(event_loop.create_proxy()),
        installed: paths::is_installed(),
        update_ready: Mutex::new(None),
        updating: AtomicBool::new(false),
    });

    if app.installed {
        let a = app.clone();
        thread::spawn(move || {
            // po starcie systemu sieć bywa jeszcze niegotowa: ponawiamy co 30 s (do 8 prób)
            for _ in 0..8 {
                if a.update_cycle(false, true) {
                    break;
                }
                thread::sleep(Duration::from_secs(30));
            }
            loop {
                thread::sleep(Duration::from_secs(6 * 60 * 60));
                a.update_cycle(false, false);
            }
        });
    }

    // zegar Pomodoro
    let ticker = app.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(250));
        let s = ticker.pomo_settings();
        let fx = ticker.pomo.lock().unwrap().tick(&s, Instant::now());
        if fx.broadcast {
            ticker.pomo_apply(fx);
        }
    });

    let mut ctx = WebContext::new(Some(paths::webview_dir(&store.dir)));
    let (w, h) = size(store.settings()["layout"].as_str().unwrap_or(""));
    let window = WindowBuilder::new()
        .with_title("Spotify Widget")
        .with_inner_size(LogicalSize::new(w, h))
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_maximizable(false)
        .with_always_on_top(store.flag("onTop", true))
        .with_skip_taskbar(true)
        .with_undecorated_shadow(false)
        .with_window_icon(app_icon())
        .with_visible(false)
        .build(&event_loop)
        .expect("okno");
    window.set_outer_position(start_position(&store, &window));
    let web = match build_web(&app, &mut ctx, &window, Which::Main, "renderer/index.html") {
        Ok(w) => w,
        Err(e) => {
            winutil::message(&format!("WebView2: {e}\nhttps://developer.microsoft.com/microsoft-edge/webview2/"));
            return;
        }
    };
    let main = View { web, window };

    let (items_app, events_app) = (app.clone(), app.clone());
    let tray = winutil::Tray::new(
        &key,
        move || {
            let a = &items_app;
            let item = |id, label: String, checked, enabled| winutil::MenuItem { id, label, checked, enabled };
            let sep = || item(0, String::new(), false, false);
            vec![
                item(1, a.tr("trayToggle").into(), false, true),
                item(2, a.tr("traySettings").into(), false, true),
                item(3, a.tr("trayOnTop").into(), a.store().flag("onTop", true), true),
                item(4, a.tr("autostart").into(), a.installed && a.autostart(), a.installed),
                sep(),
                item(9, format!("{} {VERSION}", a.tr("trayVersion")), false, false),
                item(7, a.tr("trayAutoUpd").into(), a.store().flag("autoUpdateOnStart", true), a.installed),
                if a.update_ready.lock().unwrap().is_some() {
                    item(8, a.tr("trayInstall").into(), false, true)
                } else {
                    item(8, a.tr("trayCheck").into(), false, a.installed)
                },
                sep(),
                item(5, a.tr("trayLogout").into(), false, a.sp.has_tokens()),
                item(6, a.tr("trayQuit").into(), false, true),
            ]
        },
        move |e| {
            let a = &events_app;
            match e {
                winutil::TrayEvent::Click | winutil::TrayEvent::Menu(1) => a.send(Ui::Toggle),
                winutil::TrayEvent::Show => a.send(Ui::Show),
                winutil::TrayEvent::Menu(2) => a.send(Ui::OpenSettings),
                winutil::TrayEvent::Menu(3) => { let v = !a.store().flag("onTop", true); a.store().set("onTop", json!(v)); a.send(Ui::OnTop(v)); }
                winutil::TrayEvent::Menu(4) => winutil::set_autostart(&install::run_key(), &paths::installed_exe(), !a.autostart()),
                winutil::TrayEvent::Menu(5) => a.logout(),
                winutil::TrayEvent::Menu(7) => a.store().set("autoUpdateOnStart", json!(!a.store().flag("autoUpdateOnStart", true))),
                winutil::TrayEvent::Menu(8) => {
                    if !a.install_ready() {
                        let a = a.clone();
                        thread::spawn(move || a.update_cycle(true, false));
                    }
                }
                winutil::TrayEvent::Menu(6) => a.send(Ui::Quit),
                winutil::TrayEvent::Menu(_) => {}
            }
        },
    );

    let mut settings: Option<View> = None;
    let mut save_position: Option<Instant> = None;
    let mut shown = false;
    // przeciąganie okna: (pozycja kursora, pozycja okna) z chwili naciśnięcia
    let mut drag: Option<((i32, i32), PhysicalPosition<i32>)> = None;

    event_loop.run(move |event, target, flow| {
        *flow = save_position.map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
        // zabezpieczenie: okno bez mostu window.sp byłoby martwe, więc raz je przeładuj
        if let Event::UserEvent(Ui::Loaded(which)) = &event {
            let v = if *which == Which::Main { Some(&main) } else { settings.as_ref() };
            if let Some(v) = v {
                let _ = v.web.evaluate_script("if (!window.__sp && !sessionStorage.swRetry) { sessionStorage.swRetry = 1; location.reload(); }");
            }
        }
        match event {
            Event::UserEvent(e) => match e {
                Ui::Reply(which, id, value) => {
                    let v = if which == Which::Main { Some(&main) } else { settings.as_ref() };
                    if let Some(v) = v {
                        let _ = v.web.evaluate_script(&format!("window.__sp && window.__sp.res({id}, {value})"));
                    }
                }
                Ui::Emit(name, value) => {
                    let js = format!("window.__sp && window.__sp.emit('{name}', {value})");
                    for v in [Some(&main), settings.as_ref()].into_iter().flatten() {
                        let _ = v.web.evaluate_script(&js);
                    }
                }
                Ui::Loaded(Which::Main) => {
                    if !shown {
                        shown = true;
                        main.window.set_visible(true);
                    }
                }
                Ui::Loaded(Which::Settings) => {
                    if let Some(v) = &settings {
                        v.window.set_visible(true);
                        v.window.set_focus();
                        let _ = v.web.focus();
                    }
                }
                Ui::OpenSettings => match &settings {
                    Some(v) => {
                        v.window.set_minimized(false);
                        v.window.set_visible(true);
                        v.window.set_focus();
                    }
                    None => settings = open_settings(&app, &mut ctx, target),
                },
                Ui::Toggle => main.window.set_visible(!main.window.is_visible()),
                Ui::Show => {
                    main.window.set_visible(true);
                    main.window.set_focus();
                }
                Ui::Hide => main.window.set_visible(false),
                Ui::Resize => apply_layout(app.store(), &main.window),
                Ui::OnTop(on) => main.window.set_always_on_top(on),
                Ui::Drag => {
                    if winutil::primary_button_down() {
                        drag = main.window.outer_position().ok().map(|p| (winutil::cursor(), p));
                    }
                }
                Ui::Retitle => {
                    if let Some(v) = &settings {
                        v.window.set_title(app.tr("settingsTitle"));
                    }
                }
                Ui::Quit => {
                    if save_position.take().is_some() {
                        store_position(&app, &main.window);
                    }
                    if let Some(t) = &tray { t.remove(); }
                    // aktualizacja pobrana, ale niezainstalowana: instaluje się po zamknięciu (bez ponownego uruchamiania)
                    if let Some(file) = app.update_ready.lock().unwrap().take() {
                        update::run_installer(&file, false);
                    }
                    *flow = ControlFlow::Exit;
                }
            },
            Event::WindowEvent { window_id, event, .. } => match event {
                WindowEvent::CloseRequested if window_id == main.window.id() => main.window.set_visible(false),
                WindowEvent::CloseRequested => settings = None,
                WindowEvent::Moved(_) if window_id == main.window.id() && shown => {
                    let at = Instant::now() + Duration::from_millis(500);
                    save_position = Some(at);
                    *flow = ControlFlow::WaitUntil(at);
                }
                _ => {}
            },
            _ => {}
        }
        // własne przesuwanie zamiast systemowego: działa też, gdy okno nie jest aktywne
        if let Some(((cx, cy), from)) = drag {
            if winutil::primary_button_down() {
                let (x, y) = winutil::cursor();
                main.window.set_outer_position(PhysicalPosition::new(from.x + x - cx, from.y + y - cy));
                *flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(8));
            } else {
                drag = None;
            }
        }
        if save_position.is_some_and(|t| Instant::now() >= t) {
            save_position = None;
            store_position(&app, &main.window);
            if *flow != ControlFlow::Exit && drag.is_none() {
                *flow = ControlFlow::Wait;
            }
        }
    });
}
