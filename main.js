const { app, BrowserWindow, Tray, Menu, ipcMain, nativeImage, shell, screen, safeStorage } = require('electron');
const path = require('path');
const fs = require('fs');
const http = require('http');
const crypto = require('crypto');
const { promisify } = require('node:util');

// Stały folder danych (ustawienia + logowanie), niezależny od nazwy produktu i od instalatora
app.setPath('userData', process.env.SW_DATA_DIR || path.join(app.getPath('appData'), 'spotify-widget'));

const isLinux = process.platform === 'linux';
const appImage = isLinux && app.isPackaged && path.isAbsolute(process.env.APPIMAGE || '') ? process.env.APPIMAGE : null;
const isSupportedPackage = !!appImage || (app.isPackaged && process.platform === 'win32');
const autostartFile = path.join(app.getPath('appData'), 'autostart', require('./package.json').desktopName);

const REDIRECT_PORT = 8888;
const REDIRECT_URI = `http://127.0.0.1:${REDIRECT_PORT}/callback`;
const SCOPES = [
  'user-read-playback-state',
  'user-modify-playback-state',
  'user-read-currently-playing',
  'playlist-read-private',
  'playlist-read-collaborative',
  'user-library-read',    // serduszko: sprawdzenie, czy utwór jest polubiony
  'user-library-modify',  // serduszko: dodawanie/usuwanie z polubionych
].join(' ');

// Dwa układy okna: standardowy (większy) i minimalistyczny (niski, poziomy pasek)
const SIZES = { standard: { w: 300, h: 168 }, compact: { w: 340, h: 112 } };
const THEMES = ['liquid', 'retro', 'terminal', 'gameboy', 'neon', 'vaporwave', 'win98', 'winamp', 'glass', 'y2k', 'sakura', 'higanbana'];
const I18N = require('./renderer/i18n.js');
const L = I18N.t;
const getSettings = () => ({ theme: 'liquid', layout: 'standard', lang: 'en', lyrics: false, ...((typeof store !== 'undefined' && store.settings) || {}) });
const curSize = () => SIZES[getSettings().layout] || SIZES.standard;

let win, tray;
let store = {};
const storePath = () => path.join(app.getPath('userData'), 'store.json');

function loadStore() {
  try { store = JSON.parse(fs.readFileSync(storePath(), 'utf8')); } catch { store = {}; }
}
function saveStore() {
  try { fs.writeFileSync(storePath(), JSON.stringify(store, null, 2)); } catch {}
}
function enc(s) {
  if (safeStorage.isEncryptionAvailable()) return 'enc:' + safeStorage.encryptString(s).toString('base64');
  return 'raw:' + s;
}
function dec(s) {
  if (!s) return null;
  try {
    if (s.startsWith('enc:')) return safeStorage.decryptString(Buffer.from(s.slice(4), 'base64'));
    return s.slice(4);
  } catch { return null; }
}

// ---------- Auth (Authorization Code + PKCE) ----------
let tokens = null; // { access, refresh, expires }

function loadTokens() {
  const refresh = dec(store.refresh);
  if (refresh) tokens = { access: null, refresh, expires: 0 };
}

async function tokenRequest(params) {
  const res = await fetch('https://accounts.spotify.com/api/token', {
    method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({ client_id: store.clientId, ...params }),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const err = new Error(data.error_description || data.error || L('tokenError'));
    err.permanent = res.status === 400 || res.status === 401; // np. invalid_grant: token faktycznie nieważny
    throw err;
  }
  tokens = {
    access: data.access_token,
    refresh: data.refresh_token || (tokens && tokens.refresh),
    expires: Date.now() + (data.expires_in - 30) * 1000,
  };
  store.refresh = enc(tokens.refresh);
  saveStore();
}

let refreshing = null; // jedno odświeżenie naraz (start aplikacji woła API równolegle)
async function ensureToken() {
  if (!tokens) return false;
  if (tokens.access && Date.now() < tokens.expires) return true;
  if (!refreshing) {
    refreshing = tokenRequest({ grant_type: 'refresh_token', refresh_token: tokens.refresh })
      .then(() => true)
      .catch((e) => {
        // wylogowujemy tylko, gdy token jest naprawdę nieważny; brak sieci to stan chwilowy
        if (e && e.permanent) { tokens = null; delete store.refresh; saveStore(); }
        return false;
      })
      .finally(() => { refreshing = null; });
  }
  return refreshing;
}

let loginServer = null;
function login(clientId) {
  return new Promise((resolve, reject) => {
    store.clientId = clientId.trim();
    saveStore();
    const verifier = crypto.randomBytes(64).toString('base64url');
    const challenge = crypto.createHash('sha256').update(verifier).digest('base64url');
    const state = crypto.randomBytes(8).toString('hex');

    if (loginServer) { try { loginServer.close(); } catch {} }
    const timeout = setTimeout(() => { try { server.close(); } catch {} reject(new Error(L('loginTimeout'))); }, 180000);

    const server = http.createServer(async (req, res) => {
      const url = new URL(req.url, `http://127.0.0.1:${REDIRECT_PORT}`);
      if (url.pathname !== '/callback') { res.writeHead(404); return res.end(); }
      const done = (msg) => {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(`<body style="font-family:sans-serif;background:#121212;color:#fff;text-align:center;padding-top:80px"><h2>${msg}</h2><p>${L('loginClose')}</p></body>`);
        clearTimeout(timeout);
        server.close();
      };
      if (url.searchParams.get('state') !== state || url.searchParams.get('error') || !url.searchParams.get('code')) {
        done(L('loginFailed'));
        return reject(new Error(url.searchParams.get('error') || L('loginFailed')));
      }
      try {
        await tokenRequest({
          grant_type: 'authorization_code',
          code: url.searchParams.get('code'),
          redirect_uri: REDIRECT_URI,
          code_verifier: verifier,
        });
        done(L('loginOk'));
        resolve(true);
      } catch (e) {
        done(L('loginError'));
        reject(e);
      }
    });
    loginServer = server;
    server.on('error', (e) => { clearTimeout(timeout); reject(new Error(L('portBusy') + e.message)); });
    server.listen(REDIRECT_PORT, '127.0.0.1', () => {
      const q = new URLSearchParams({
        client_id: store.clientId,
        response_type: 'code',
        redirect_uri: REDIRECT_URI,
        scope: SCOPES,
        state,
        code_challenge_method: 'S256',
        code_challenge: challenge,
      });
      shell.openExternal('https://accounts.spotify.com/authorize?' + q.toString());
    });
  });
}

// ---------- Spotify API ----------
async function api(method, endpoint, body, retry = true) {
  if (!(await ensureToken())) return { status: tokens ? 0 : 401, data: null }; // 0 = chwilowy brak połączenia, 401 = wylogowany
  let res;
  try {
    res = await fetch('https://api.spotify.com/v1' + endpoint, {
      method,
      headers: {
        Authorization: 'Bearer ' + tokens.access,
        ...(body ? { 'Content-Type': 'application/json' } : {}),
      },
      body: body ? JSON.stringify(body) : undefined,
    });
  } catch {
    return { status: 0, data: null };
  }
  if (res.status === 401 && retry) { tokens.access = null; return api(method, endpoint, body, false); }
  let data = null;
  if (res.status !== 204) { try { data = await res.json(); } catch {} }
  return { status: res.status, data };
}

const errMsg = (r) => {
  const raw = r.data && r.data.error && r.data.error.message;
  // konto spoza listy testerów aplikacji w trybie deweloperskim Spotify
  if (r.status === 403 && raw && /dashboard|not registered/i.test(raw)) return L('notTester');
  if (r.status === 429) return L('rateLimit');
  return raw || (r.status === 0 ? L('noNet') : L('errN', { n: r.status }));
};

function simplifyState(d) {
  if (!d || !d.item) return null;
  const it = d.item;
  const imgs = (it.album && it.album.images) || (it.images) || [];
  return {
    playing: !!d.is_playing,
    title: it.name,
    artist: (it.artists || []).map((a) => a.name).join(', ') || (it.show && it.show.publisher) || '',
    artist1: (it.artists && it.artists[0] && it.artists[0].name) || '', // pierwszy wykonawca (do wyszukiwania napisów)
    album: (it.album && it.album.name) || '',
    art: imgs.length ? imgs[0].url : null,
    duration: it.duration_ms,
    progress: d.progress_ms || 0,
    shuffle: !!d.shuffle_state,
    volume: d.device ? d.device.volume_percent : null,
    device: d.device ? d.device.name : null,
    context: d.context ? d.context.uri : null,
    uri: it.uri || null,       // do serduszka (polubione)
    kind: it.type || 'track',  // 'track' | 'episode'
  };
}

ipcMain.handle('auth:status', async () => ({
  clientId: store.clientId || '',
  loggedIn: !!tokens && (await ensureToken()),
  redirectUri: REDIRECT_URI,
}));
ipcMain.handle('auth:login', async (_e, clientId) => {
  try { await login(clientId); return { ok: true }; } catch (e) { return { ok: false, error: e.message }; }
});
ipcMain.handle('auth:logout', () => { tokens = null; delete store.refresh; saveStore(); return true; });

// ---------- Polubione utwory (serduszko) ----------
// Od lutego 2026 Spotify zastąpiło /me/tracks endpointami /me/library (po URI). Przy 404/405 próbujemy starych.
const trackId = (uri) => (String(uri).match(/^spotify:track:([A-Za-z0-9]+)$/) || [])[1];
const needsScope = (r) => r.status === 403 && /scope/i.test(errMsg(r));

ipcMain.handle('library:contains', async (_e, uri) => {
  const id = trackId(uri);
  if (!id) return { ok: false, error: L('notTrack') };
  let r = await api('GET', `/me/library/contains?uris=${encodeURIComponent(uri)}`);
  if (r.status === 404 || r.status === 405) r = await api('GET', `/me/tracks/contains?ids=${id}`);
  if (needsScope(r)) return { ok: false, needScope: true };
  if (r.status === 200 && Array.isArray(r.data)) return { ok: true, saved: !!r.data[0] };
  return { ok: false, error: errMsg(r) };
});

ipcMain.handle('library:set', async (_e, uri, save) => {
  const id = trackId(uri);
  if (!id) return { ok: false, error: L('notTrack') };
  const method = save ? 'PUT' : 'DELETE';
  let r = await api(method, `/me/library?uris=${encodeURIComponent(uri)}`);
  if (r.status === 404 || r.status === 405) r = await api(method, `/me/tracks?ids=${id}`);
  if (needsScope(r)) return { ok: false, needScope: true };
  return r.status < 300 ? { ok: true, saved: !!save } : { ok: false, error: errMsg(r) };
});

// ponowne logowanie (nowe uprawnienia): otwiera stronę zgody Spotify, używa zapisanego Client ID
ipcMain.handle('auth:relogin', async () => {
  if (!store.clientId) return { ok: false, error: 'Brak Client ID' };
  try { await login(store.clientId); return { ok: true }; } catch (e) { return { ok: false, error: e.message }; }
});

ipcMain.handle('player:state', async () => {
  const r = await api('GET', '/me/player?additional_types=episode');
  if (r.status === 401) return { auth: false };
  if (r.status === 204 || !r.data) return { auth: true, state: null };
  if (r.status !== 200) return { auth: true, state: null, error: errMsg(r) };
  return { auth: true, state: simplifyState(r.data) };
});
ipcMain.handle('player:toggle', async (_e, playing) => {
  const r = await api('PUT', playing ? '/me/player/pause' : '/me/player/play');
  return r.status < 300 ? { ok: true } : { ok: false, error: errMsg(r) };
});
ipcMain.handle('player:next', async () => { const r = await api('POST', '/me/player/next'); return { ok: r.status < 300, error: r.status >= 300 ? errMsg(r) : null }; });
ipcMain.handle('player:prev', async () => { const r = await api('POST', '/me/player/previous'); return { ok: r.status < 300, error: r.status >= 300 ? errMsg(r) : null }; });
ipcMain.handle('player:shuffle', async (_e, on) => { const r = await api('PUT', `/me/player/shuffle?state=${on}`); return { ok: r.status < 300 }; });
ipcMain.handle('player:seek', async (_e, ms) => { const r = await api('PUT', `/me/player/seek?position_ms=${Math.round(ms)}`); return { ok: r.status < 300 }; });
ipcMain.handle('player:volume', async (_e, v) => { const r = await api('PUT', `/me/player/volume?volume_percent=${Math.round(v)}`); return { ok: r.status < 300 }; });

ipcMain.handle('playlists:get', async () => {
  const out = [];
  let url = '/me/playlists?limit=50';
  for (let i = 0; i < 6 && url; i++) {
    const r = await api('GET', url);
    if (r.status !== 200) return { ok: false, error: errMsg(r), items: out };
    for (const p of r.data.items || []) {
      if (!p) continue;
      out.push({ id: p.id, name: p.name, uri: p.uri, image: p.images && p.images.length ? p.images[p.images.length - 1].url : null });
    }
    url = r.data.next ? r.data.next.replace('https://api.spotify.com/v1', '') : null;
  }
  return { ok: true, items: out };
});
const LIKED_URI = 'spotify:collection:tracks';
// opts (opcjonalnie): { offsetUri } = zacznij od tego utworu w playliście; { uris } = odtwórz dokładnie te utwory (Polubione)
ipcMain.handle('playlists:play', async (_e, openUri, opts = {}) => {
  let uri = openUri;
  if (openUri === LIKED_URI) {
    // Polubione utwory = kontekst "spotify:user:<id>:collection"
    const me = await api('GET', '/me');
    if (me.data && me.data.id) uri = `spotify:user:${me.data.id}:collection`;
  }
  const body = opts.uris
    ? { uris: opts.uris }
    : { context_uri: uri, ...(opts.offsetUri ? { offset: { uri: opts.offsetUri } } : {}) };
  let r = await api('PUT', '/me/player/play', body);
  if (r.status === 404) {
    // brak aktywnego urządzenia: przełącz na pierwsze dostępne (np. Spotify na PC)
    const d = await api('GET', '/me/player/devices');
    const dev = d.data && d.data.devices && d.data.devices[0];
    if (!dev) return { ok: false, error: L('noDevice') };
    r = await api('PUT', `/me/player/play?device_id=${dev.id}`, body);
  }
  if (r.status >= 300 && opts.offsetUri && /^spotify:track:[A-Za-z0-9]+$/.test(opts.offsetUri)) {
    shell.openExternal(opts.offsetUri); // wybrany utwór: otwórz w aplikacji Spotify
    return { ok: true, opened: true };
  }
  if (r.status >= 300 && (openUri === LIKED_URI || /^spotify:(playlist|album|artist|show):[A-Za-z0-9]+$/.test(openUri))) {
    // API odmówiło (np. DJ / playlisty algorytmiczne) - otwórz w aplikacji Spotify
    shell.openExternal(openUri);
    return { ok: true, opened: true };
  }
  return r.status < 300 ? { ok: true } : { ok: false, error: errMsg(r) };
});

// Utwory playlisty / Polubionych do wyboru. Od lutego 2026 lista utworów (GET /playlists/{id}/items) jest dostępna tylko
// dla playlist użytkownika lub współdzielonych (nie dla DJ-a, miksów Spotify ani cudzych), stąd komunikat „restricted”.
ipcMain.handle('playlists:tracks', async (_e, uri, offset = 0) => {
  const limit = 50;
  let r;
  if (uri === LIKED_URI) {
    for (const base of ['/me/tracks', '/me/library/tracks']) {
      r = await api('GET', `${base}?limit=${limit}&offset=${offset}`);
      if (r.status === 200) break;
    }
  } else {
    const id = (String(uri).match(/^spotify:playlist:([A-Za-z0-9]+)$/) || [])[1];
    if (!id) return { ok: false, error: L('notPlaylist') };
    r = await api('GET', `/playlists/${id}/items?limit=${limit}&offset=${offset}&additional_types=track`);
    if (r.status === 404 || r.status === 405) r = await api('GET', `/playlists/${id}/tracks?limit=${limit}&offset=${offset}`);
  }
  if (r.status === 403 || r.status === 404) {
    if (needsScope(r)) return { ok: false, needScope: true };
    return { ok: false, restricted: true, error: L('restricted') };
  }
  if (r.status !== 200 || !r.data) return { ok: false, error: errMsg(r) };
  const items = (r.data.items || [])
    .map((e) => (e && (e.item || e.track)) || null)
    .filter((t) => t && t.uri && t.type !== 'episode' && !t.is_local)
    .map((t) => ({ uri: t.uri, name: t.name, artist: (t.artists || []).map((a) => a.name).join(', '), ms: t.duration_ms || 0 }));
  return { ok: true, items, total: r.data.total || items.length, more: !!r.data.next };
});

// ---------- Pomodoro (silnik w procesie głównym: działa też przy ukrytym widgecie) ----------
const POMO_DEFAULTS = { enabled: false, focusMin: 25, shortMin: 5, longMin: 15, sessions: 4, autoStart: true, sound: true, music: true, musicUri: '', musicName: '', preset: '25/5' };
const POMO_PRESETS = { '25/5': [25, 5, 15], '45/15': [45, 15, 30], '50/10': [50, 10, 20], '90/20': [90, 20, 30] }; // [focus, krótka, długa]
const getPomo = () => ({ ...POMO_DEFAULTS, ...(store.pomo || {}) });
const POMO_SCALE = Number(process.env.SW_POMO_SCALE) || 1; // tylko do testów: np. 60 = minuta trwa sekundę
const pomoMs = (mode) => {
  const s = getPomo();
  const min = mode === 'focus' ? s.focusMin : mode === 'short' ? s.shortMin : s.longMin;
  return (Math.max(1, min) * 60000) / POMO_SCALE;
};
const pomo = { mode: 'focus', session: 1, running: false, endsAt: 0, remainMs: null, musicPaused: false };

function pomoState() {
  const s = getPomo();
  const total = pomoMs(pomo.mode);
  const remain = pomo.running ? Math.max(0, pomo.endsAt - Date.now()) : (pomo.remainMs == null ? total : pomo.remainMs);
  return { mode: pomo.mode, session: pomo.session, sessions: s.sessions, running: pomo.running, remainMs: Math.round(remain), totalMs: Math.round(total), settings: s };
}
let pomoLastSec = -1;
function pomoBroadcast() {
  const st = pomoState();
  pomoLastSec = Math.ceil(st.remainMs / 1000);
  for (const w of BrowserWindow.getAllWindows()) if (!w.isDestroyed()) w.webContents.send('pomo:state', st);
}
function pomoSound(kind) { // 'work' = zaczyna się praca, 'break' = zaczyna się przerwa; dźwięk gra widget (Web Audio)
  if (getPomo().sound && win && !win.isDestroyed()) win.webContents.send('pomo:sound', kind);
}

// muzyka na czas pracy: kontekst (playlista) startowany przez API, na przerwie pauza
async function startContext(uri) {
  let r = await api('PUT', '/me/player/play', { context_uri: uri });
  if (r.status === 404) {
    const d = await api('GET', '/me/player/devices');
    const dev = d.data && d.data.devices && d.data.devices[0];
    if (dev) r = await api('PUT', `/me/player/play?device_id=${dev.id}`, { context_uri: uri });
  }
  return r.status < 300;
}
async function findPlaylist(query) { // playlista Spotify o danej nazwie, wyszukana w czasie działania (bez wpisanych na sztywno ID)
  const r = await api('GET', `/search?q=${encodeURIComponent(query)}&type=playlist&limit=10`);
  const items = ((r.data && r.data.playlists && r.data.playlists.items) || []).filter(Boolean);
  const p = items.find((x) => x.owner && x.owner.id === 'spotify') || items[0];
  return p ? { uri: p.uri, name: p.name, image: p.images && p.images[0] ? p.images[0].url : null } : null;
}
// domyślna muzyka do pracy: oficjalna playlista Spotify wskazana przez usera (można wybrać własną w ustawieniach)
const POMO_DEFAULT_MUSIC = 'spotify:playlist:37i9dQZF1DWT5lkChsPmpy';
async function pomoPlayMusic() {
  const s = getPomo();
  if (!s.music || !tokens) return;
  await startContext(s.musicUri || POMO_DEFAULT_MUSIC);
}
async function pomoPauseMusic() { if (getPomo().music && tokens) await api('PUT', '/me/player/pause'); }
async function pomoResumeMusic() { if (getPomo().music && tokens) await api('PUT', '/me/player/play'); }

function pomoStart() {
  if (pomo.running) return;
  const remain = pomo.remainMs == null ? pomoMs(pomo.mode) : pomo.remainMs;
  const fresh = pomo.remainMs == null;
  pomo.running = true; pomo.endsAt = Date.now() + remain; pomo.remainMs = null;
  if (pomo.mode === 'focus') { if (fresh || !pomo.musicPaused) pomoPlayMusic(); else pomoResumeMusic(); }
  pomo.musicPaused = false;
  pomoBroadcast();
}
function pomoPause() {
  if (!pomo.running) return;
  pomo.remainMs = Math.max(0, pomo.endsAt - Date.now());
  pomo.running = false;
  if (pomo.mode === 'focus') { pomo.musicPaused = true; pomoPauseMusic(); }
  pomoBroadcast();
}
function pomoReset() {
  const wasFocus = pomo.running && pomo.mode === 'focus';
  pomo.running = false; pomo.remainMs = null; pomo.musicPaused = false;
  if (wasFocus) pomoPauseMusic();
  pomoBroadcast();
}
function pomoSetMode(mode) {
  if (!['focus', 'short', 'long'].includes(mode)) return;
  const wasFocus = pomo.running && pomo.mode === 'focus';
  pomo.mode = mode; pomo.running = false; pomo.remainMs = null; pomo.musicPaused = false;
  if (wasFocus) pomoPauseMusic();
  pomoBroadcast();
}
function pomoNext(auto) { // auto = blok skończył się sam; false = użytkownik pominął
  const s = getPomo();
  const prev = pomo.mode;
  if (prev === 'focus') pomo.mode = pomo.session >= s.sessions ? 'long' : 'short';
  else { pomo.session = prev === 'long' ? 1 : pomo.session + 1; pomo.mode = 'focus'; }
  pomo.remainMs = null; pomo.musicPaused = false;
  const run = auto ? s.autoStart : pomo.running; // po pominięciu zostaje tak, jak było (grał = gra dalej)
  pomo.running = run; pomo.endsAt = run ? Date.now() + pomoMs(pomo.mode) : 0;
  pomoSound(pomo.mode === 'focus' ? 'work' : 'break');
  if (pomo.mode === 'focus') { if (run) pomoPlayMusic(); } else pomoPauseMusic();
  pomoBroadcast();
}
setInterval(() => {
  if (!pomo.running) return;
  if (Date.now() >= pomo.endsAt) { pomoNext(true); return; }
  const sec = Math.ceil((pomo.endsAt - Date.now()) / 1000);
  if (sec !== pomoLastSec) pomoBroadcast(); // wysyłamy raz na sekundę
}, 250);

ipcMain.handle('pomo:get', () => pomoState());
ipcMain.handle('pomo:cmd', (_e, cmd, arg) => {
  if (cmd === 'toggle') (pomo.running ? pomoPause() : pomoStart());
  else if (cmd === 'reset') pomoReset();
  else if (cmd === 'skip') pomoNext(false);
  else if (cmd === 'mode') pomoSetMode(arg);
  return pomoState();
});
ipcMain.handle('pomo:set', (_e, patch = {}) => {
  const cur = getPomo();
  const next = { ...cur };
  const num = (v, lo, hi, d) => Math.min(hi, Math.max(lo, Math.round(Number(v)) || d));
  if ('enabled' in patch) next.enabled = !!patch.enabled;
  if ('autoStart' in patch) next.autoStart = !!patch.autoStart;
  if ('sound' in patch) next.sound = !!patch.sound;
  if ('music' in patch) next.music = !!patch.music;
  if ('focusMin' in patch) { next.focusMin = num(patch.focusMin, 1, 180, cur.focusMin); next.preset = 'custom'; }
  if ('shortMin' in patch) { next.shortMin = num(patch.shortMin, 1, 60, cur.shortMin); next.preset = 'custom'; }
  if ('longMin' in patch) { next.longMin = num(patch.longMin, 1, 120, cur.longMin); next.preset = 'custom'; }
  if ('sessions' in patch) next.sessions = num(patch.sessions, 1, 12, cur.sessions);
  if (patch.preset && POMO_PRESETS[patch.preset]) { [next.focusMin, next.shortMin, next.longMin] = POMO_PRESETS[patch.preset]; next.preset = patch.preset; }
  if ('musicUri' in patch) { next.musicUri = String(patch.musicUri || ''); next.musicName = String(patch.musicName || ''); }
  store.pomo = next; saveStore();
  if (cur.enabled && !next.enabled) { pomoPause(); pomoReset(); } // wyłączenie Pomodoro zatrzymuje timer
  pomoBroadcast();
  return pomoState();
});
ipcMain.handle('pomo:suggest', async () => { // propozycje spokojnej muzyki do pracy (wyszukiwane w Spotify)
  const names = ['Deep Focus', 'Lo-Fi Beats', 'Peaceful Piano'];
  const found = await Promise.all(names.map((n) => findPlaylist(n).catch(() => null)));
  return found.filter(Boolean);
});
// ---------- Okno ----------
function applyLayoutSize() {
  if (!win || win.isDestroyed()) return;
  const b = win.getBounds();
  const s = curSize();
  const area = screen.getDisplayMatching(b).workArea;
  const x = Math.max(area.x, Math.min(b.x, area.x + area.width - s.w));
  const y = Math.max(area.y, Math.min(b.y, area.y + area.height - s.h)); // nie wychodź poza ekran
  win.setBounds({ x, y, width: s.w, height: s.h });
}

// ---------- Ustawienia wyglądu (preset + układ) ----------
ipcMain.handle('settings:get', () => getSettings());
ipcMain.handle('settings:set', (_e, patch) => {
  const cur = getSettings();
  const next = { ...cur };
  if (patch && THEMES.includes(patch.theme)) next.theme = patch.theme;
  if (patch && SIZES[patch.layout]) next.layout = patch.layout;
  if (patch && I18N.langs.includes(patch.lang)) next.lang = patch.lang;
  if (patch && typeof patch.lyrics === 'boolean') next.lyrics = patch.lyrics;
  store.settings = next;
  saveStore();
  if (next.layout !== cur.layout) applyLayoutSize();
  if (next.lang !== cur.lang) { I18N.setLang(next.lang); buildTrayMenu(); if (settingsWin && !settingsWin.isDestroyed()) settingsWin.setTitle(L('settingsTitle')); }
  for (const w of BrowserWindow.getAllWindows()) if (!w.isDestroyed()) w.webContents.send('settings:changed', next);
  return next;
});
ipcMain.handle('settings:open', () => openSettings());

// ---------- Napisy (zsynchronizowane teksty z LRCLIB; tylko gdy włączone w ustawieniach) ----------
// Wysyłamy do lrclib.net wyłącznie tytuł, wykonawcę, album i długość utworu (bez żadnych danych konta).
const lyricsCache = new Map();
function parseLrc(s) {
  const out = [];
  for (const line of String(s).split(/\r?\n/)) {
    const ts = [...line.matchAll(/\[(\d+):(\d+(?:\.\d+)?)\]/g)];
    if (!ts.length) continue;
    const text = line.replace(/\[[^\]]*\]/g, '').trim();
    for (const m of ts) out.push({ t: Math.round((Number(m[1]) * 60 + Number(m[2])) * 1000), text });
  }
  return out.sort((a, b) => a.t - b.t);
}
async function lrclib(pathAndQuery) {
  const ac = new AbortController();
  const to = setTimeout(() => ac.abort(), 8000);
  try {
    const r = await fetch('https://lrclib.net/api/' + pathAndQuery, { signal: ac.signal, headers: { 'User-Agent': 'Spotify-Widget (https://github.com/Botipy/spotify-widget)' } });
    if (!r.ok) return { status: r.status };
    return { status: 200, data: await r.json() };
  } finally { clearTimeout(to); }
}
async function fetchLyrics(q) {
  const dur = Math.round((q.durationMs || 0) / 1000);
  const artist = q.artist1 || q.artist || '';
  let rec = null;
  if (q.album && dur) {
    const r = await lrclib('get?' + new URLSearchParams({ track_name: q.title, artist_name: artist, album_name: q.album, duration: String(dur) }));
    if (r.status === 200 && r.data && r.data.syncedLyrics) rec = r.data;
  }
  const cleaned = q.title.replace(/\s*[-–(\[].*$/, '').trim();
  for (const name of [q.title, cleaned]) {
    if (rec || !name) continue;
    const r = await lrclib('search?' + new URLSearchParams({ track_name: name, artist_name: artist }));
    if (r.status === 200 && Array.isArray(r.data)) {
      const c = r.data.filter((x) => x.syncedLyrics && (!dur || Math.abs((x.duration || 0) - dur) <= 4));
      c.sort((a, b) => Math.abs((a.duration || 0) - dur) - Math.abs((b.duration || 0) - dur));
      rec = c[0] || null;
    }
  }
  if (!rec) return { ok: false, notFound: true };
  const lines = parseLrc(rec.syncedLyrics);
  return lines.length ? { ok: true, lines } : { ok: false, notFound: true };
}
ipcMain.handle('lyrics:get', async (_e, q) => {
  if (!getSettings().lyrics || !q || !q.title) return { ok: false };
  const key = q.uri || (q.artist + '|' + q.title);
  if (lyricsCache.has(key)) return lyricsCache.get(key);
  let out;
  try { out = await fetchLyrics(q); } catch { return { ok: false }; } // błąd sieci: bez cache, spróbujemy przy następnym utworze
  lyricsCache.set(key, out);
  if (lyricsCache.size > 80) lyricsCache.delete(lyricsCache.keys().next().value);
  return out;
});

function getOpenAtLogin() {
  if (!isSupportedPackage) return false;
  if (!isLinux) return app.getLoginItemSettings().openAtLogin;
  try {
    return !/^Hidden\s*=\s*true\s*$/m.test(fs.readFileSync(autostartFile, 'utf8'));
  } catch (error) {
    if (error.code !== 'ENOENT') console.error(error);
    return false;
  }
}

function quoteDesktopExec(value) {
  const escaped = value.replace(/["`$\\]/g, '\\$&').replaceAll('\\', '\\\\')
    .replaceAll('%', '%%').replaceAll('\n', '\\n').replaceAll('\r', '\\r').replaceAll('\t', '\\t');
  return `"${escaped}"`;
}

function setOpenAtLogin(enabled, executable = appImage) {
  if (!isSupportedPackage) return false;
  if (!isLinux) {
    app.setLoginItemSettings({ openAtLogin: enabled });
    return true;
  }

  try {
    if (enabled) {
      // Desktop launchers can reject an Exec executable path containing '=' or '%'.
      const exec = `/bin/sh -c ${quoteDesktopExec('exec "$0"')} ${quoteDesktopExec(executable)}`;
      fs.mkdirSync(path.dirname(autostartFile), { recursive: true });
      const temporaryFile = `${autostartFile}.tmp`;
      fs.writeFileSync(temporaryFile, `[Desktop Entry]\nType=Application\nName=Spotify Widget\nExec=${exec}\n`);
      fs.renameSync(temporaryFile, autostartFile);
    } else {
      fs.rmSync(autostartFile, { force: true });
    }
    return true;
  } catch (error) {
    console.error(error);
    return false;
  }
}

ipcMain.handle('app:get', () => ({
  version: app.getVersion(),
  canOpenAtLogin: isSupportedPackage,
  canUpdate: !!autoUpdater,
  onTop: store.onTop !== false,
  openAtLogin: getOpenAtLogin(),
  autoUpdateOnStart: store.autoUpdateOnStart !== false,
  updateReady,
  loggedIn: !!tokens,
}));
ipcMain.handle('app:set', (_e, key, value) => {
  const v = !!value;
  if (key === 'onTop') setOnTop(v);
  else if (key === 'openAtLogin') { if (!setOpenAtLogin(v)) return false; }
  else if (key === 'autoUpdateOnStart' && autoUpdater) { store.autoUpdateOnStart = v; saveStore(); }
  else return false;
  buildTrayMenu(); // synchronizuj zaznaczenia w menu zasobnika
  return true;
});
ipcMain.handle('app:checkUpdates', () => {
  if (!autoUpdater) return { ok: false, error: L('packagedOnly') };
  manualCheck = true;
  autoUpdater.checkForUpdates().catch(() => say(L('updCheckFail')));
  return { ok: true };
});
ipcMain.handle('app:installUpdate', () => { if (autoUpdater && updateReady) autoUpdater.quitAndInstall(true, true); return !!(autoUpdater && updateReady); });
ipcMain.handle('app:logout', () => {
  tokens = null; delete store.refresh; saveStore();
  if (win && !win.isDestroyed()) win.webContents.send('auth:loggedOut');
  return true;
});

let settingsWin = null;
function openSettings() {
  if (settingsWin && !settingsWin.isDestroyed()) { settingsWin.show(); settingsWin.focus(); return; }
  settingsWin = new BrowserWindow({
    width: 1020, height: 760, minWidth: 820, minHeight: 520,
    title: L('settingsTitle'), backgroundColor: '#0c0916', autoHideMenuBar: true,
    icon: path.join(__dirname, 'assets', 'icon.png'),
    webPreferences: { preload: path.join(__dirname, 'preload.js'), contextIsolation: true, nodeIntegration: false },
  });
  settingsWin.setMenuBarVisibility(false);
  settingsWin.loadFile(path.join(__dirname, 'renderer', 'settings.html'));
  settingsWin.on('closed', () => { settingsWin = null; });
}
function skipX11Taskbar(windowId) {
  return new Promise((resolve, reject) => {
    const client = require('x11').createClient({ disableBigRequests: true }, async (error) => {
      if (error) return reject(error);
      try {
        const internAtom = promisify(client.InternAtom.bind(client));
        const [state, skipTaskbar, geometry] = await Promise.all([
          internAtom(false, '_NET_WM_STATE'),
          internAtom(false, '_NET_WM_STATE_SKIP_TASKBAR'),
          promisify(client.GetGeometry.bind(client))(windowId),
        ]);
        const sendMessage = promisify(client.SendClientMessage.bind(client));
        // EWMH expects an add request from a normal application for mapped windows.
        await sendMessage(geometry.windowid, windowId, state, 32, [1, skipTaskbar, 0, 1]);
        resolve();
      } catch (error) {
        reject(error);
      } finally {
        client.terminate();
      }
    });
    client.once('error', reject);
  });
}

function showWidget(position = win.getBounds()) {
  const hidden = !win.isVisible();
  win.show();
  // X11 window managers can override the position when mapping the window.
  if (isLinux && hidden) win.setPosition(position.x, position.y);
}

function toggleWidget() {
  if (win.isVisible()) win.hide();
  else showWidget();
}

ipcMain.handle('win:hide', () => win && win.hide());
ipcMain.handle('win:quit', () => app.quit());
ipcMain.handle('win:openUrl', (_e, url) => { if (/^https:\/\//.test(url)) shell.openExternal(url); });

function setOnTop(on) {
  store.onTop = on;
  saveStore();
  if (win) win.setAlwaysOnTop(on, on ? 'floating' : 'normal');
  buildTrayMenu();
}

function startPosition() {
  const b = store.bounds;
  const s = curSize();
  if (b) {
    const area = screen.getDisplayMatching({ x: b.x, y: b.y, width: s.w, height: s.h }).workArea;
    if (b.x >= area.x - 50 && b.x < area.x + area.width && b.y >= area.y - 50 && b.y < area.y + area.height) return b;
  }
  const area = screen.getPrimaryDisplay().workArea;
  return { x: area.x + area.width - s.w - 20, y: area.y + area.height - s.h - 20 };
}

function createWindow() {
  const pos = startPosition();
  const s = curSize();
  win = new BrowserWindow({
    ...(isLinux ? {} : { x: pos.x, y: pos.y }), width: s.w, height: s.h,
    frame: false, transparent: true, resizable: false, maximizable: false,
    skipTaskbar: true, hasShadow: false, show: false,
    alwaysOnTop: store.onTop !== false,
    icon: path.join(__dirname, 'assets', 'icon.png'),
    webPreferences: { preload: path.join(__dirname, 'preload.js'), contextIsolation: true, nodeIntegration: false, backgroundThrottling: false },
  });
  if (store.onTop !== false) win.setAlwaysOnTop(true, 'floating');
  win.loadFile(path.join(__dirname, 'renderer', 'index.html'));
  win.once('ready-to-show', () => showWidget(pos));
  if (isLinux) win.on('show', () => {
    skipX11Taskbar(win.getNativeWindowHandle().readUInt32LE()).catch((error) => {
      console.error('Could not hide the widget from the taskbar:', error);
    });
  });
  win.on(isLinux ? 'move' : 'moved', () => { const b = win.getBounds(); store.bounds = { x: b.x, y: b.y }; saveStore(); });
  win.on('closed', () => {
    win = null;
    if (settingsWin && !settingsWin.isDestroyed()) settingsWin.close();
  });
}

// ---------- Autoaktualizacje (GitHub Releases) ----------
let autoUpdater = null;
let updateReady = false;
let manualCheck = false;
const say = (m) => { for (const w of [win, settingsWin]) if (w && !w.isDestroyed()) w.webContents.send('update:status', m); };

function setupUpdater() {
  if (!isSupportedPackage) return;
  ({ autoUpdater } = require('electron-updater'));
  autoUpdater.autoDownload = true;
  autoUpdater.autoInstallOnAppQuit = true;
  if (appImage) autoUpdater.on('appimage-filename-updated', (file) => {
    if (getOpenAtLogin()) setOpenAtLogin(true, file);
  });
  // Faza startowa: pierwsze sprawdzenie po uruchomieniu (np. z autostartu Windowsa).
  // Jeśli jest nowsza wersja, instalujemy ją i restartujemy automatycznie. Późniejsze sprawdzenia
  // (co 6 h) nie przerywają słuchania: instalują dopiero po zamknięciu albo z menu.
  let startupPhase = true;
  let startupTries = 0;
  setTimeout(() => { startupPhase = false; }, 10 * 60 * 1000);

  autoUpdater.on('update-available', (i) => say(L('updDownloading', { v: i.version })));
  autoUpdater.on('update-not-available', () => {
    startupPhase = false;
    // sprzątanie: pobrany wcześniej instalator (ok. 230 MB w folderze cache) nie jest już potrzebny
    if (process.env.LOCALAPPDATA) {
      fs.rm(path.join(process.env.LOCALAPPDATA, 'spotify-widget-updater'), { recursive: true, force: true }, () => {});
    }
    if (manualCheck) say(L('updLatest', { v: app.getVersion() }));
    manualCheck = false;
  });
  autoUpdater.on('update-downloaded', (i) => {
    updateReady = true;
    buildTrayMenu();
    // bezpiecznik przed pętlą restartów: tej samej wersji nie próbujemy automatycznie częściej niż co 15 min
    const last = store.autoInstall;
    const recent = last && last.version === i.version && Date.now() - last.at < 15 * 60 * 1000;
    if (startupPhase && store.autoUpdateOnStart !== false && !recent) {
      startupPhase = false;
      store.autoInstall = { version: i.version, at: Date.now() };
      saveStore();
      say(L('updInstalling', { v: i.version }));
      setTimeout(() => autoUpdater.quitAndInstall(true, true), 2500); // chwila, żeby komunikat był widoczny
    } else {
      say(L('updReady', { v: i.version }));
    }
  });
  autoUpdater.on('error', () => { if (manualCheck) say(L('updCheckFail')); manualCheck = false; });

  const check = () => autoUpdater.checkForUpdates().catch(() => {});
  // po starcie systemu sieć bywa jeszcze niegotowa: ponawiamy sprawdzenie co 30 s (do 8 prób)
  const startupCheck = () => autoUpdater.checkForUpdates().catch(() => {
    if (startupPhase && ++startupTries < 8) setTimeout(startupCheck, 30000);
  });
  startupCheck();
  setInterval(check, 6 * 60 * 60 * 1000);
}

function buildTrayMenu() {
  if (!tray) return;
  tray.setContextMenu(Menu.buildFromTemplate([
    { label: L('trayToggle'), click: toggleWidget },
    { label: L('traySettings'), click: () => openSettings() },
    { label: L('trayOnTop'), type: 'checkbox', checked: store.onTop !== false, click: (m) => setOnTop(m.checked) },
    { label: L('autostart'), type: 'checkbox', enabled: isSupportedPackage, checked: getOpenAtLogin(),
      click: (m) => { setOpenAtLogin(m.checked); buildTrayMenu(); } },
    { type: 'separator' },
    { label: L('trayVersion', { v: app.getVersion() }), enabled: false },
    { label: L('trayAutoUpd'), type: 'checkbox', enabled: !!autoUpdater, checked: store.autoUpdateOnStart !== false,
      click: (m) => { store.autoUpdateOnStart = m.checked; saveStore(); } },
    updateReady
      ? { label: L('trayInstall'), click: () => autoUpdater.quitAndInstall(true, true) }
      : { label: L('trayCheck'), enabled: !!autoUpdater, click: () => { manualCheck = true; autoUpdater.checkForUpdates().catch(() => say(L('updCheckFail'))); } },
    { type: 'separator' },
    { label: L('trayLogout'), click: () => { tokens = null; delete store.refresh; saveStore(); win.webContents.send('auth:loggedOut'); } },
    { label: L('trayQuit'), click: () => app.quit() },
  ]));
}

if (!app.requestSingleInstanceLock()) {
  app.quit();
} else {
  app.on('second-instance', () => { if (win) { showWidget(); win.focus(); } });
  app.whenReady().then(() => {
    loadStore();
    I18N.setLang(getSettings().lang);
    loadTokens();
    createWindow();
    tray = new Tray(nativeImage.createFromPath(path.join(__dirname, 'assets', 'icon.png')).resize({ width: 16, height: 16 }));
    tray.setToolTip('Spotify Widget');
    tray.on('click', toggleWidget);
    setupUpdater();
    buildTrayMenu();
  });
  app.on('window-all-closed', () => app.quit());
}



