// Odpowiednik preload.js: window.sp, tylko w głównej ramce (iframe'y podglądu dostają atrapę z renderer.js).
// Wstrzykiwany w HTML przez serwer plików, więc zawsze działa przed skryptami strony.
(() => {
  if (window !== window.top) return;
  let n = 0;
  const pending = new Map(), listeners = {};
  const call = (cmd) => (...args) => new Promise((resolve) => {
    const id = ++n;
    pending.set(id, resolve);
    window.chrome.webview.postMessage(JSON.stringify({ id, cmd, args }));
  });
  const on = (name) => (cb) => { (listeners[name] = listeners[name] || []).push(cb); };
  Object.defineProperty(window, '__sp', { value: Object.freeze({
    res(id, v) { const f = pending.get(id); if (f) { pending.delete(id); f(v); } },
    emit(name, v) { for (const cb of listeners[name] || []) { try { cb(v); } catch (e) { console.error(e); } } },
  }) });
  // Przesuwanie okna: elementy z -webkit-app-region: drag (najbliższy przodek decyduje, no-drag wygrywa).
  addEventListener('mousedown', (e) => {
    if (e.button !== 0) return;
    for (let el = e.target; el instanceof Element; el = el.parentElement) {
      const region = getComputedStyle(el).getPropertyValue('-webkit-app-region');
      if (region === 'no-drag') return;
      if (region === 'drag') {
        e.preventDefault();
        window.chrome.webview.postMessage(JSON.stringify({ id: 0, cmd: 'win:drag', args: [] }));
        return;
      }
    }
  }, true);
  const map = {
    authStatus: 'auth:status', login: 'auth:login', logout: 'auth:logout', relogin: 'auth:relogin',
    libContains: 'library:contains', libSet: 'library:set',
    state: 'player:state', toggle: 'player:toggle', next: 'player:next', prev: 'player:prev', shuffle: 'player:shuffle', seek: 'player:seek', volume: 'player:volume',
    playlists: 'playlists:get', playPlaylist: 'playlists:play', playlistTracks: 'playlists:tracks', lyricsGet: 'lyrics:get',
    getSettings: 'settings:get', setSettings: 'settings:set', openSettings: 'settings:open',
    appGet: 'app:get', appSet: 'app:set', appCheckUpdates: 'app:checkUpdates', appInstallUpdate: 'app:installUpdate', appLogout: 'app:logout',
    pomoGet: 'pomo:get', pomoCmd: 'pomo:cmd', pomoSet: 'pomo:set', pomoSuggest: 'pomo:suggest',
    hide: 'win:hide', quit: 'win:quit', openUrl: 'win:openUrl',
  };
  const sp = {};
  for (const [name, cmd] of Object.entries(map)) sp[name] = call(cmd);
  Object.assign(sp, {
    onLoggedOut: on('auth:loggedOut'), onUpdate: on('update:status'), onSettings: on('settings:changed'),
    onPomo: on('pomo:state'), onPomoSound: on('pomo:sound'),
  });
  Object.defineProperty(window, 'sp', { value: Object.freeze(sp) });
})();
