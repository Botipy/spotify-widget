// Silnik Pomodoro (działa w tle, także przy ukrytym widgecie). Port 1:1 z main.js.
use serde_json::{json, Value};
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Music {
    Play,   // start playlisty od nowa
    Resume, // wznowienie po pauzie
    Pause,
}

#[derive(Default, Debug)]
pub struct Effects {
    pub music: Vec<Music>,
    pub sound: Option<&'static str>,
    pub broadcast: bool,
}

pub struct Pomo {
    pub mode: &'static str,
    pub session: u64,
    pub running: bool,
    ends: Instant,
    remain: Option<Duration>,
    music_paused: bool,
    last_sec: u64,
    scale: f64,
}

pub fn settings(saved: &Value) -> Value {
    let mut s = json!({ "enabled": false, "focusMin": 25, "shortMin": 5, "longMin": 15, "sessions": 4, "autoStart": true, "sound": true, "music": true, "musicUri": "", "musicName": "", "preset": "25/5" });
    if let Some(o) = saved.as_object() {
        for (k, v) in o {
            s[k] = v.clone();
        }
    }
    s
}

pub fn patch(cur: &Value, p: &Value) -> Value {
    let mut next = cur.clone();
    let truthy = |v: &Value| v.as_bool().unwrap_or_else(|| v.as_f64().is_some_and(|n| n != 0.0));
    for k in ["enabled", "autoStart", "sound", "music"] {
        if let Some(v) = p.get(k) {
            next[k] = json!(truthy(v));
        }
    }
    for (k, lo, hi) in [("focusMin", 1.0, 180.0), ("shortMin", 1.0, 60.0), ("longMin", 1.0, 120.0), ("sessions", 1.0, 12.0)] {
        if let Some(v) = p.get(k) {
            let n = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).map(f64::round);
            if let Some(n) = n.filter(|n| *n != 0.0) {
                next[k] = json!(n.clamp(lo, hi) as u64);
            }
            if k != "sessions" {
                next["preset"] = json!("custom");
            }
        }
    }
    let preset = match p["preset"].as_str() {
        Some("25/5") => Some((25, 5, 15)),
        Some("45/15") => Some((45, 15, 30)),
        Some("50/10") => Some((50, 10, 20)),
        Some("90/20") => Some((90, 20, 30)),
        _ => None,
    };
    if let Some((f, s, l)) = preset {
        next["focusMin"] = json!(f);
        next["shortMin"] = json!(s);
        next["longMin"] = json!(l);
        next["preset"] = p["preset"].clone();
    }
    if let Some(v) = p.get("musicUri") {
        next["musicUri"] = json!(v.as_str().unwrap_or(""));
        next["musicName"] = json!(p["musicName"].as_str().unwrap_or(""));
    }
    next
}

impl Pomo {
    pub fn new(scale: f64) -> Self {
        Pomo { mode: "focus", session: 1, running: false, ends: Instant::now(), remain: None, music_paused: false, last_sec: u64::MAX, scale }
    }

    fn length(&self, s: &Value) -> Duration {
        let key = match self.mode { "focus" => "focusMin", "short" => "shortMin", _ => "longMin" };
        Duration::from_secs_f64(s[key].as_f64().unwrap_or(25.0).max(1.0) * 60.0 / self.scale)
    }

    fn left(&self, s: &Value, now: Instant) -> Duration {
        if self.running { self.ends.saturating_duration_since(now) } else { self.remain.unwrap_or_else(|| self.length(s)) }
    }

    pub fn state(&mut self, s: &Value, now: Instant) -> Value {
        let left = self.left(s, now);
        self.last_sec = left.as_secs_f64().ceil() as u64;
        json!({ "mode": self.mode, "session": self.session, "sessions": s["sessions"], "running": self.running,
                "remainMs": left.as_millis() as u64, "totalMs": self.length(s).as_millis() as u64, "settings": s })
    }

    fn start(&mut self, s: &Value, now: Instant, fx: &mut Effects) {
        if self.running {
            return;
        }
        let fresh = self.remain.is_none();
        self.ends = now + self.left(s, now);
        self.running = true;
        self.remain = None;
        if self.mode == "focus" {
            fx.music.push(if fresh || !self.music_paused { Music::Play } else { Music::Resume });
        }
        self.music_paused = false;
        fx.broadcast = true;
    }

    fn pause(&mut self, now: Instant, fx: &mut Effects) {
        if !self.running {
            return;
        }
        self.remain = Some(self.ends.saturating_duration_since(now));
        self.running = false;
        if self.mode == "focus" {
            self.music_paused = true;
            fx.music.push(Music::Pause);
        }
        fx.broadcast = true;
    }

    /// reset (mode = None) albo przełączenie trybu
    fn stop(&mut self, mode: Option<&'static str>, fx: &mut Effects) {
        let was_focus = self.running && self.mode == "focus";
        if let Some(m) = mode {
            self.mode = m;
        }
        self.running = false;
        self.remain = None;
        self.music_paused = false;
        if was_focus {
            fx.music.push(Music::Pause);
        }
        fx.broadcast = true;
    }

    fn next(&mut self, auto: bool, s: &Value, now: Instant, fx: &mut Effects) {
        let prev = self.mode;
        if prev == "focus" {
            self.mode = if self.session >= s["sessions"].as_u64().unwrap_or(4) { "long" } else { "short" };
        } else {
            self.session = if prev == "long" { 1 } else { self.session + 1 };
            self.mode = "focus";
        }
        self.remain = None;
        self.music_paused = false;
        // po pominięciu zostaje tak, jak było (grał = gra dalej)
        self.running = if auto { s["autoStart"] == true } else { self.running };
        if self.running {
            self.ends = now + self.length(s);
        }
        fx.sound = Some(if self.mode == "focus" { "work" } else { "break" });
        if self.mode != "focus" {
            fx.music.push(Music::Pause);
        } else if self.running {
            fx.music.push(Music::Play);
        }
        fx.broadcast = true;
    }

    pub fn command(&mut self, cmd: &str, arg: &str, s: &Value, now: Instant) -> Effects {
        let mut fx = Effects::default();
        match cmd {
            "toggle" if self.running => self.pause(now, &mut fx),
            "toggle" => self.start(s, now, &mut fx),
            "reset" => self.stop(None, &mut fx),
            "skip" => self.next(false, s, now, &mut fx),
            "mode" => {
                if let Some(m) = ["focus", "short", "long"].into_iter().find(|m| *m == arg) {
                    self.stop(Some(m), &mut fx);
                }
            }
            "disable" => {
                self.pause(now, &mut fx);
                self.stop(None, &mut fx);
            }
            _ => {}
        }
        fx
    }

    pub fn tick(&mut self, s: &Value, now: Instant) -> Effects {
        let mut fx = Effects::default();
        if !self.running {
            return fx;
        }
        if now >= self.ends {
            self.next(true, s, now, &mut fx);
        } else if self.left(s, now).as_secs_f64().ceil() as u64 != self.last_sec {
            fx.broadcast = true; // raz na sekundę
        }
        fx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_cycle() {
        let s = settings(&json!({ "sessions": 2 }));
        let mut p = Pomo::new(1.0);
        let t = Instant::now();
        assert_eq!(p.command("toggle", "", &s, t).music, vec![Music::Play]);
        assert_eq!(p.command("toggle", "", &s, t + Duration::from_secs(60)).music, vec![Music::Pause]);
        assert_eq!(p.state(&s, t)["remainMs"], 24 * 60 * 1000);
        assert_eq!(p.command("toggle", "", &s, t).music, vec![Music::Resume]);
        let mut seen = Vec::new();
        let mut now = t;
        for _ in 0..5 {
            now += Duration::from_secs(3600);
            let fx = p.tick(&s, now);
            seen.push((p.mode, p.session, p.running, fx.sound.unwrap()));
        }
        assert_eq!(seen, vec![("short", 1, true, "break"), ("focus", 2, true, "work"), ("long", 2, true, "break"), ("focus", 1, true, "work"), ("short", 1, true, "break")]);
    }

    #[test]
    fn patch_limits() {
        let s = settings(&Value::Null);
        let n = patch(&s, &json!({ "focusMin": "999", "shortMin": "", "sessions": 0 }));
        assert_eq!((n["focusMin"].as_u64(), n["shortMin"].as_u64(), n["sessions"].as_u64()), (Some(180), Some(5), Some(4)));
        assert_eq!(n["preset"], "custom");
        let n = patch(&n, &json!({ "preset": "50/10" }));
        assert_eq!((n["focusMin"].as_u64(), n["longMin"].as_u64(), n["preset"].as_str()), (Some(50), Some(20), Some("50/10")));
    }
}
