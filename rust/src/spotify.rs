// Logowanie (Authorization Code + PKCE) i Spotify Web API. Port 1:1 z main.js.
use crate::{i18n, migrate, store::Store, winutil};
use base64::{engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}, Engine};
use reqwest::{blocking::Client, Method};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const REDIRECT_URI: &str = "http://127.0.0.1:8888/callback";
const SCOPES: &str = "user-read-playback-state user-modify-playback-state user-read-currently-playing playlist-read-private playlist-read-collaborative user-library-read user-library-modify";
pub const LIKED_URI: &str = "spotify:collection:tracks";

/// Adresy można podmienić tylko w kompilacji testowej (--features mock); zwykły exe zawsze rozmawia ze Spotify.
pub fn base(var: &str, real: &str) -> String {
    #[cfg(feature = "mock")]
    if let Ok(v) = std::env::var(var) {
        return v;
    }
    let _ = var;
    real.to_string()
}

#[derive(Clone)]
struct Tokens {
    access: Option<String>,
    refresh: String,
    expires: Instant,
}

pub struct Spotify {
    pub store: Arc<Store>,
    pub http: Client,
    tokens: Mutex<Option<Tokens>>,
    refreshing: Mutex<()>,
    login_gen: AtomicU64,
}

pub struct Res {
    pub status: u16, // 0 = chwilowy brak połączenia, 401 = wylogowany
    pub data: Value,
}

fn random(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("RNG");
    b
}

pub fn is_id(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric())
}

/// spotify:<kind>:<id> dla dozwolonych rodzajów
pub fn uri_id<'a>(uri: &'a str, kinds: &[&str]) -> Option<&'a str> {
    let mut it = uri.splitn(3, ':');
    (it.next()? == "spotify" && kinds.contains(&it.next()?)).then_some(())?;
    it.next().filter(|id| is_id(id))
}

pub fn encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

impl Spotify {
    pub fn new(store: Arc<Store>) -> Self {
        let mut refresh = dec(&store.string("refresh"));
        if refresh.is_none() {
            // token po wersji Electron: odszyfruj i zapisz w naszym formacie
            refresh = migrate::electron_token(&store);
            if let Some(e) = refresh.as_deref().and_then(enc) {
                store.set("refresh", json!(e));
            }
        }
        let http = Client::builder().timeout(Duration::from_secs(15)).build().expect("HTTP");
        Spotify {
            store,
            http,
            tokens: Mutex::new(refresh.map(|refresh| Tokens { access: None, refresh, expires: Instant::now() })),
            refreshing: Mutex::new(()),
            login_gen: AtomicU64::new(0),
        }
    }

    fn t(&self, key: &str) -> &'static str {
        i18n::t(&self.store.lang(), key)
    }

    pub fn has_tokens(&self) -> bool {
        self.tokens.lock().unwrap().is_some()
    }

    pub fn logout(&self) {
        *self.tokens.lock().unwrap() = None;
        self.store.set("refresh", Value::Null);
    }

    /// Err((komunikat, czy_trwały))
    fn token_request(&self, params: &[(&str, &str)]) -> Result<(), (String, bool)> {
        let client_id = self.store.string("clientId");
        let mut form = vec![("client_id", client_id.as_str())];
        form.extend_from_slice(params);
        let res = self
            .http
            .post(base("SW_TOKEN_URL", "https://accounts.spotify.com/api/token"))
            .form(&form)
            .send()
            .map_err(|_| (self.t("noNet").to_string(), false))?;
        let status = res.status().as_u16();
        let data: Value = res.json().unwrap_or(Value::Null);
        if status >= 300 {
            let msg = data["error_description"].as_str().or(data["error"].as_str()).unwrap_or(self.t("tokenError"));
            return Err((msg.to_string(), status == 400 || status == 401));
        }
        let access = data["access_token"].as_str().ok_or_else(|| (self.t("tokenError").to_string(), false))?;
        let mut t = self.tokens.lock().unwrap();
        if t.is_none() && params.iter().any(|p| *p == ("grant_type", "refresh_token")) {
            return Err((String::new(), false)); // użytkownik wylogował się w trakcie odświeżania
        }
        let refresh = data["refresh_token"]
            .as_str()
            .map(str::to_string)
            .or_else(|| t.as_ref().map(|t| t.refresh.clone()))
            .ok_or_else(|| (self.t("tokenError").to_string(), false))?;
        let life = data["expires_in"].as_u64().unwrap_or(3600).saturating_sub(30);
        if let Some(e) = enc(&refresh) {
            self.store.set("refresh", json!(e));
        }
        *t = Some(Tokens { access: Some(access.to_string()), refresh, expires: Instant::now() + Duration::from_secs(life) });
        Ok(())
    }

    fn valid_access(&self) -> Option<String> {
        let t = self.tokens.lock().unwrap();
        let t = t.as_ref()?;
        t.access.clone().filter(|_| Instant::now() < t.expires)
    }

    /// Jedno odświeżenie naraz. Wylogowanie tylko przy trwałym błędzie tokenu.
    pub fn ensure_token(&self) -> Option<String> {
        if let Some(a) = self.valid_access() {
            return Some(a);
        }
        let _guard = self.refreshing.lock().unwrap();
        if let Some(a) = self.valid_access() {
            return Some(a);
        }
        let refresh = self.tokens.lock().unwrap().as_ref()?.refresh.clone();
        match self.token_request(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)]) {
            Ok(()) => self.valid_access(),
            Err((_, permanent)) => {
                if permanent {
                    self.logout();
                }
                None
            }
        }
    }

    pub fn api(&self, method: &str, endpoint: &str, body: Option<&Value>) -> Res {
        for attempt in 0..2 {
            let Some(access) = self.ensure_token() else {
                return Res { status: if self.has_tokens() { 0 } else { 401 }, data: Value::Null };
            };
            let url = base("SW_API_BASE", "https://api.spotify.com/v1") + endpoint;
            let m = Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET);
            let mut req = self.http.request(m, url).bearer_auth(access);
            req = match body {
                Some(b) => req.json(b),
                None if method != "GET" => req.header("Content-Length", "0"), // Spotify odrzuca PUT/POST bez długości (411)
                None => req,
            };
            let Ok(res) = req.send() else { return Res { status: 0, data: Value::Null } };
            let status = res.status().as_u16();
            if status == 401 && attempt == 0 {
                if let Some(t) = self.tokens.lock().unwrap().as_mut() {
                    t.access = None;
                }
                continue;
            }
            let data = if status == 204 { Value::Null } else { res.json().unwrap_or(Value::Null) };
            return Res { status, data };
        }
        Res { status: 401, data: Value::Null }
    }

    pub fn err_msg(&self, r: &Res) -> String {
        let raw = r.data["error"]["message"].as_str().unwrap_or("");
        let low = raw.to_lowercase();
        match r.status {
            403 if low.contains("dashboard") || low.contains("not registered") => self.t("notTester").into(),
            429 => self.t("rateLimit").into(),
            _ if !raw.is_empty() => raw.into(),
            0 => self.t("noNet").into(),
            n => format!("{} {n}", self.t("errN")),
        }
    }

    fn ok_or_error(&self, r: Res) -> Value {
        if r.status > 0 && r.status < 300 { json!({ "ok": true }) } else { json!({ "ok": false, "error": self.err_msg(&r) }) }
    }

    fn needs_scope(&self, r: &Res) -> bool {
        r.status == 403 && self.err_msg(r).to_lowercase().contains("scope")
    }

    // ---------- logowanie ----------
    pub fn login(&self, client_id: &str) -> Result<(), String> {
        self.store.set("clientId", json!(client_id.trim()));
        let verifier = URL_SAFE_NO_PAD.encode(random(64));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state: String = random(8).iter().map(|b| format!("{b:02x}")).collect();
        // nowe logowanie unieważnia poprzednie oczekujące (zwalnia port)
        let gen = self.login_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let mut listener = None;
        for _ in 0..20 {
            match TcpListener::bind("127.0.0.1:8888") {
                Ok(l) => { listener = Some(l); break; }
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
        let listener = listener.ok_or_else(|| self.t("portBusy").to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;

        let q = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", client_id.trim())
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", REDIRECT_URI)
            .append_pair("scope", SCOPES)
            .append_pair("state", &state)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge)
            .finish();
        winutil::open_external(&(base("SW_AUTH_URL", "https://accounts.spotify.com/authorize") + "?" + &q));

        let deadline = Instant::now() + Duration::from_secs(180);
        while Instant::now() < deadline && self.login_gen.load(Ordering::SeqCst) == gen {
            let Ok((mut sock, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(100));
                continue;
            };
            let _ = sock.set_nonblocking(false);
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 4096];
            let mut head = Vec::new();
            while !head.windows(2).any(|w| w == b"\r\n") && head.len() < 16384 {
                match sock.read(&mut buf) {
                    Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&head);
            let target = head.split_whitespace().nth(1).unwrap_or("");
            let Ok(url) = url::Url::parse(&format!("http://127.0.0.1:8888{target}")) else { continue };
            if url.path() != "/callback" {
                let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                continue;
            }
            let param = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
            let code = param("code").filter(|_| param("state").as_deref() == Some(&state) && param("error").is_none());
            let result = match code {
                None => Err((self.t("loginFailed"), param("error").unwrap_or_else(|| self.t("loginFailed").into()))),
                Some(code) => self
                    .token_request(&[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", REDIRECT_URI), ("code_verifier", &verifier)])
                    .map_err(|(m, _)| (self.t("loginError"), m)),
            };
            let msg = match &result { Ok(()) => self.t("loginOk"), Err((m, _)) => m };
            let page = format!("<body style=\"font-family:sans-serif;background:#121212;color:#fff;text-align:center;padding-top:80px\"><h2>{msg}</h2><p>{}</p></body>", self.t("loginClose"));
            let _ = sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len()).as_bytes());
            return result.map_err(|(_, detail)| detail);
        }
        Err(self.t("loginTimeout").into())
    }

    fn login_reply(&self, client_id: &str) -> Value {
        match self.login(client_id) {
            Ok(()) => json!({ "ok": true }),
            Err(e) => json!({ "ok": false, "error": e }),
        }
    }

    // ---------- polecenia z interfejsu ----------
    pub fn handle(&self, cmd: &str, a: &[Value]) -> Value {
        let arg = |i: usize| a.get(i).cloned().unwrap_or(Value::Null);
        let text = |i: usize| a.get(i).and_then(Value::as_str).unwrap_or("").to_string();
        let number = |i: usize| a.get(i).and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok())).unwrap_or(0.0).round() as i64;
        match cmd {
            "auth:status" => json!({ "clientId": self.store.string("clientId"), "loggedIn": self.has_tokens() && self.ensure_token().is_some(), "redirectUri": REDIRECT_URI }),
            "auth:login" => self.login_reply(&text(0)),
            "auth:relogin" => {
                let id = self.store.string("clientId");
                if id.is_empty() { json!({ "ok": false, "error": self.t("noClientId") }) } else { self.login_reply(&id) }
            }
            "auth:logout" => { self.logout(); json!(true) }
            "library:contains" | "library:set" => {
                let uri = text(0);
                let Some(id) = uri_id(&uri, &["track"]) else { return json!({ "ok": false, "error": self.t("notTrack") }) };
                let save = arg(1).as_bool().unwrap_or(false);
                let contains = cmd == "library:contains";
                let method = if contains { "GET" } else if save { "PUT" } else { "DELETE" };
                let sub = if contains { "/contains" } else { "" };
                let mut r = self.api(method, &format!("/me/library{sub}?uris={}", encode(&uri)), None);
                if r.status == 404 || r.status == 405 {
                    r = self.api(method, &format!("/me/tracks{sub}?ids={id}"), None);
                }
                if self.needs_scope(&r) {
                    json!({ "ok": false, "needScope": true })
                } else if contains && r.status == 200 && r.data.is_array() {
                    json!({ "ok": true, "saved": r.data[0].as_bool().unwrap_or(false) })
                } else if !contains && r.status > 0 && r.status < 300 {
                    json!({ "ok": true, "saved": save })
                } else {
                    json!({ "ok": false, "error": self.err_msg(&r) })
                }
            }
            "player:state" => {
                let r = self.api("GET", "/me/player?additional_types=episode", None);
                match r.status {
                    401 => json!({ "auth": false }),
                    204 => json!({ "auth": true, "state": null }),
                    200 => json!({ "auth": true, "state": simplify_state(&r.data) }),
                    _ => json!({ "auth": true, "state": null, "error": self.err_msg(&r) }),
                }
            }
            "player:toggle" => {
                let path = if arg(0).as_bool().unwrap_or(false) { "/me/player/pause" } else { "/me/player/play" };
                let r = self.api("PUT", path, None);
                self.ok_or_error(r)
            }
            "player:next" => { let r = self.api("POST", "/me/player/next", None); self.ok_or_error(r) }
            "player:prev" => { let r = self.api("POST", "/me/player/previous", None); self.ok_or_error(r) }
            "player:shuffle" => {
                let r = self.api("PUT", &format!("/me/player/shuffle?state={}", arg(0).as_bool().unwrap_or(false)), None);
                json!({ "ok": r.status > 0 && r.status < 300 })
            }
            "player:seek" => {
                let r = self.api("PUT", &format!("/me/player/seek?position_ms={}", number(0).max(0)), None);
                json!({ "ok": r.status > 0 && r.status < 300 })
            }
            "player:volume" => {
                let r = self.api("PUT", &format!("/me/player/volume?volume_percent={}", number(0).clamp(0, 100)), None);
                json!({ "ok": r.status > 0 && r.status < 300 })
            }
            "playlists:get" => self.playlists(),
            "playlists:play" => self.play(&text(0), &arg(1)),
            "playlists:tracks" => self.tracks(&text(0), number(1).max(0)),
            _ => Value::Null,
        }
    }

    fn playlists(&self) -> Value {
        let mut out = Vec::new();
        let mut url = Some("/me/playlists?limit=50".to_string());
        for _ in 0..6 {
            let Some(u) = url.take() else { break };
            let r = self.api("GET", &u, None);
            if r.status != 200 {
                return json!({ "ok": false, "error": self.err_msg(&r), "items": out });
            }
            for p in r.data["items"].as_array().into_iter().flatten().filter(|p| p.is_object()) {
                let image = p["images"].as_array().and_then(|i| i.last()).map(|i| i["url"].clone());
                out.push(json!({ "id": p["id"], "name": p["name"], "uri": p["uri"], "image": image }));
            }
            url = r.data["next"].as_str().and_then(|n| n.split_once("/v1/").map(|(_, rest)| format!("/{rest}")));
        }
        json!({ "ok": true, "items": out })
    }

    fn play(&self, open_uri: &str, opts: &Value) -> Value {
        let mut uri = open_uri.to_string();
        if open_uri == LIKED_URI {
            let me = self.api("GET", "/me", None);
            if let Some(id) = me.data["id"].as_str() {
                uri = format!("spotify:user:{id}:collection");
            }
        }
        let offset = opts["offsetUri"].as_str();
        let body = if opts["uris"].is_array() {
            json!({ "uris": opts["uris"] })
        } else if let Some(o) = offset {
            json!({ "context_uri": uri, "offset": { "uri": o } })
        } else {
            json!({ "context_uri": uri })
        };
        let mut r = self.api("PUT", "/me/player/play", Some(&body));
        if r.status == 404 {
            let d = self.api("GET", "/me/player/devices", None);
            let Some(dev) = d.data["devices"][0]["id"].as_str() else { return json!({ "ok": false, "error": self.t("noDevice") }) };
            r = self.api("PUT", &format!("/me/player/play?device_id={}", encode(dev)), Some(&body));
        }
        let failed = r.status == 0 || r.status >= 300;
        if failed && r.status != 0 {
            // API odmówiło: otwórz w aplikacji Spotify (tylko sprawdzone adresy spotify:)
            if let Some(o) = offset.filter(|o| uri_id(o, &["track"]).is_some()) {
                winutil::open_external(o);
                return json!({ "ok": true, "opened": true });
            }
            if open_uri == LIKED_URI || uri_id(open_uri, &["playlist", "album", "artist", "show"]).is_some() {
                winutil::open_external(open_uri);
                return json!({ "ok": true, "opened": true });
            }
        }
        self.ok_or_error(r)
    }

    fn tracks(&self, uri: &str, offset: i64) -> Value {
        let limit = 50;
        let r = if uri == LIKED_URI {
            let mut r = self.api("GET", &format!("/me/tracks?limit={limit}&offset={offset}"), None);
            if r.status != 200 {
                r = self.api("GET", &format!("/me/library/tracks?limit={limit}&offset={offset}"), None);
            }
            r
        } else {
            let Some(id) = uri_id(uri, &["playlist"]) else { return json!({ "ok": false, "error": self.t("notPlaylist") }) };
            let mut r = self.api("GET", &format!("/playlists/{id}/items?limit={limit}&offset={offset}&additional_types=track"), None);
            if r.status == 404 || r.status == 405 {
                r = self.api("GET", &format!("/playlists/{id}/tracks?limit={limit}&offset={offset}"), None);
            }
            r
        };
        if r.status == 403 || r.status == 404 {
            return if self.needs_scope(&r) { json!({ "ok": false, "needScope": true }) } else { json!({ "ok": false, "restricted": true, "error": self.t("restricted") }) };
        }
        if r.status != 200 || !r.data.is_object() {
            return json!({ "ok": false, "error": self.err_msg(&r) });
        }
        let items: Vec<Value> = r.data["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| if e["item"].is_object() { &e["item"] } else { &e["track"] })
            .filter(|t| t["uri"].is_string() && t["type"] != "episode" && t["is_local"] != true)
            .map(|t| json!({ "uri": t["uri"], "name": t["name"], "artist": artists(t), "ms": t["duration_ms"].as_u64().unwrap_or(0) }))
            .collect();
        let total = r.data["total"].as_u64().filter(|n| *n > 0).unwrap_or(items.len() as u64);
        json!({ "ok": true, "items": items, "total": total, "more": !r.data["next"].is_null() })
    }

    pub fn find_playlist(&self, query: &str) -> Option<Value> {
        let r = self.api("GET", &format!("/search?q={}&type=playlist&limit=10", encode(query)), None);
        let items: Vec<&Value> = r.data["playlists"]["items"].as_array()?.iter().filter(|p| p.is_object()).collect();
        let p = items.iter().find(|p| p["owner"]["id"] == "spotify").or(items.first())?;
        Some(json!({ "uri": p["uri"], "name": p["name"], "image": p["images"][0]["url"] }))
    }
}

fn artists(t: &Value) -> String {
    t["artists"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect::<Vec<_>>().join(", ")
}

fn simplify_state(d: &Value) -> Value {
    let it = &d["item"];
    if !it.is_object() {
        return Value::Null;
    }
    let images = if it["album"]["images"].is_array() { &it["album"]["images"] } else { &it["images"] };
    let mut artist = artists(it);
    if artist.is_empty() {
        artist = it["show"]["publisher"].as_str().unwrap_or("").to_string();
    }
    json!({
        "playing": d["is_playing"].as_bool().unwrap_or(false),
        "title": it["name"],
        "artist": artist,
        "artist1": it["artists"][0]["name"].as_str().unwrap_or(""),
        "album": it["album"]["name"].as_str().unwrap_or(""),
        "art": images[0]["url"],
        "duration": it["duration_ms"].as_u64().unwrap_or(0),
        "progress": d["progress_ms"].as_u64().unwrap_or(0),
        "shuffle": d["shuffle_state"].as_bool().unwrap_or(false),
        "volume": d["device"]["volume_percent"],
        "device": d["device"]["name"],
        "context": d["context"]["uri"],
        "uri": it["uri"],
        "kind": it["type"].as_str().unwrap_or("track"),
    })
}

// refresh token: szyfrowany Windows DPAPI (tak jak safeStorage, czytelny tylko dla tego użytkownika)
fn enc(s: &str) -> Option<String> {
    winutil::protect(s.as_bytes()).map(|b| format!("dpapi:{}", STANDARD.encode(b)))
}

fn dec(s: &str) -> Option<String> {
    let raw = STANDARD.decode(s.strip_prefix("dpapi:")?).ok()?;
    String::from_utf8(winutil::unprotect(&raw)?).ok()
}
