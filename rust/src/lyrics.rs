// Zsynchronizowane teksty z LRCLIB (tylko gdy włączone). Wysyłamy wyłącznie tytuł, wykonawcę, album i długość.
use crate::spotify::{base, Spotify};
use serde_json::{json, Value};
use std::{collections::VecDeque, sync::Mutex, time::Duration};

#[derive(Default)]
pub struct Cache(Mutex<VecDeque<(String, Value)>>);

/// "[mm:ss.xx]tekst", także kilka znaczników w jednej linii
pub fn parse_lrc(s: &str) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    for line in s.lines() {
        let (mut times, mut text, mut rest) = (Vec::new(), String::new(), line);
        while let Some(open) = rest.find('[') {
            let Some(close) = rest[open..].find(']').map(|i| open + i) else { break };
            text.push_str(&rest[..open]);
            if let Some((m, sec)) = rest[open + 1..close].split_once(':') {
                let digits = |x: &str| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit() || c == b'.');
                if digits(m) && !m.contains('.') && digits(sec) {
                    if let (Ok(m), Ok(sec)) = (m.parse::<u64>(), sec.parse::<f64>()) {
                        times.push(m * 60_000 + (sec * 1000.0).round() as u64);
                    }
                }
            }
            rest = &rest[close + 1..];
        }
        text.push_str(rest);
        for t in times {
            out.push((t, text.trim().to_string()));
        }
    }
    out.sort_by_key(|x| x.0);
    out
}

fn get(sp: &Spotify, path: &str, q: &[(&str, &str)]) -> Result<Option<Value>, ()> {
    let query = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(q).finish();
    let res = sp
        .http
        .get(format!("{}/{path}?{query}", base("SW_LRCLIB_BASE", "https://lrclib.net/api")))
        .header("User-Agent", "Spotify-Widget (https://github.com/Botipy/spotify-widget)")
        .timeout(Duration::from_secs(8))
        .send()
        .map_err(|_| ())?;
    if !res.status().is_success() {
        return Ok(None);
    }
    res.json().map(Some).map_err(|_| ())
}

/// Err = błąd sieci (nie zapamiętujemy, spróbujemy później)
fn fetch(sp: &Spotify, q: &Value) -> Result<Value, ()> {
    let title = q["title"].as_str().unwrap_or("");
    let artist = q["artist1"].as_str().filter(|a| !a.is_empty()).or(q["artist"].as_str()).unwrap_or("");
    let album = q["album"].as_str().unwrap_or("");
    let dur = (q["durationMs"].as_f64().unwrap_or(0.0) / 1000.0).round();
    let synced = |r: &Value| r["syncedLyrics"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let mut text = None;
    if !album.is_empty() && dur > 0.0 {
        let d = format!("{dur}");
        if let Some(r) = get(sp, "get", &[("track_name", title), ("artist_name", artist), ("album_name", album), ("duration", &d)])? {
            text = synced(&r);
        }
    }
    let cleaned = title.split(['-', '–', '(', '[']).next().unwrap_or("").trim();
    for name in [title, cleaned] {
        if text.is_some() || name.is_empty() {
            continue;
        }
        let Some(Value::Array(list)) = get(sp, "search", &[("track_name", name), ("artist_name", artist)])? else { continue };
        let diff = |x: &Value| (x["duration"].as_f64().unwrap_or(0.0) - dur).abs();
        text = list
            .iter()
            .filter(|x| synced(x).is_some() && (dur == 0.0 || diff(x) <= 4.0))
            .min_by(|a, b| diff(a).total_cmp(&diff(b)))
            .and_then(|x| synced(x));
    }
    let lines: Vec<Value> = parse_lrc(&text.unwrap_or_default()).into_iter().map(|(t, text)| json!({ "t": t, "text": text })).collect();
    Ok(if lines.is_empty() { json!({ "ok": false, "notFound": true }) } else { json!({ "ok": true, "lines": lines }) })
}

pub fn handle(sp: &Spotify, cache: &Cache, q: &Value) -> Value {
    let no = json!({ "ok": false });
    if sp.store.settings()["lyrics"] != true || q["title"].as_str().unwrap_or("").is_empty() {
        return no;
    }
    let key = q["uri"].as_str().map(str::to_string).unwrap_or_else(|| format!("{}|{}", q["artist"], q["title"]));
    if let Some((_, v)) = cache.0.lock().unwrap().iter().find(|(k, _)| *k == key) {
        return v.clone();
    }
    let Ok(out) = fetch(sp, q) else { return no };
    let mut c = cache.0.lock().unwrap();
    c.push_back((key, out.clone()));
    if c.len() > 80 {
        c.pop_front();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::parse_lrc;

    #[test]
    fn lrc() {
        let r = parse_lrc("[ar:Someone]\n[00:12.50]b\n[00:00.00] ♪ a ♪\r\n[01:00.00][00:30.00]chorus\n[00:40.00]\nno tag");
        assert_eq!(r, vec![(0, "♪ a ♪".into()), (12500, "b".into()), (30000, "chorus".into()), (40000, "".into()), (60000, "chorus".into())]);
        assert!(parse_lrc("").is_empty());
        assert!(parse_lrc("[broken").is_empty());
    }
}
