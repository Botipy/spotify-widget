// Autoaktualizacje z GitHub Releases (ten sam latest.yml co wcześniej). Plik sprawdzany sumą SHA-512 przed uruchomieniem.
use crate::{paths, spotify::base};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::blocking::Client;
use sha2::{Digest, Sha512};
use std::{fs, io::{Read, Write}, path::PathBuf, process::Command, time::Duration};

pub struct Release {
    pub version: String,
    file: String,
    sha512: String,
}

fn number(v: &str) -> (u64, u64, u64) {
    let mut it = v.trim().split('.').map(|p| p.parse().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// Tylko pola z najwyższego poziomu latest.yml; nazwa pliku nie może zawierać ścieżki.
pub fn parse(yml: &str) -> Option<Release> {
    let field = |k: &str| yml.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(':')).map(|v| v.trim().trim_matches(['\'', '"']).to_string());
    let r = Release { version: field("version")?, file: field("path")?, sha512: field("sha512")? };
    let safe = r.file.ends_with(".exe") && !r.file.contains(['/', '\\', ':']) && !r.file.contains("..");
    safe.then_some(r)
}

fn feed() -> String {
    base("SW_UPDATE_URL", "https://github.com/Botipy/spotify-widget/releases/latest/download")
}

fn client(timeout: u64) -> Result<Client, ()> {
    Client::builder().connect_timeout(Duration::from_secs(20)).timeout(Duration::from_secs(timeout)).user_agent("Spotify-Widget").build().map_err(|_| ())
}

/// Ok(None) = mamy najnowszą wersję
pub fn check(current: &str) -> Result<Option<Release>, ()> {
    let res = client(30)?.get(format!("{}/latest.yml", feed())).send().map_err(|_| ())?;
    let text = res.error_for_status().map_err(|_| ())?.text().map_err(|_| ())?;
    let release = parse(&text).ok_or(())?;
    Ok((number(&release.version) > number(current)).then_some(release))
}

pub fn download(r: &Release, progress: impl Fn(u8)) -> Result<PathBuf, ()> {
    let dir = paths::update_cache().join("pending");
    fs::create_dir_all(&dir).map_err(|_| ())?;
    let target = dir.join(&r.file);
    let mut res = client(1800)?.get(format!("{}/{}", feed(), r.file)).send().map_err(|_| ())?.error_for_status().map_err(|_| ())?;
    let total = res.content_length().unwrap_or(0);
    let mut out = fs::File::create(&target).map_err(|_| ())?;
    let (mut hash, mut done, mut shown, mut buf) = (Sha512::new(), 0u64, 0u8, vec![0u8; 64 * 1024]);
    loop {
        let n = res.read(&mut buf).map_err(|_| ())?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|_| ())?;
        hash.update(&buf[..n]);
        done += n as u64;
        if total > 0 {
            let pct = (done * 100 / total).min(100) as u8;
            if pct >= shown + 20 {
                shown = pct;
                progress(pct);
            }
        }
    }
    drop(out);
    if STANDARD.encode(hash.finalize()) != r.sha512 {
        let _ = fs::remove_file(&target);
        return Err(());
    }
    Ok(target)
}

pub fn run_installer(file: &PathBuf, relaunch: bool) -> bool {
    let mut args = vec!["--updated", "/S"];
    if relaunch {
        args.push("--force-run");
    }
    Command::new(file).args(args).spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yml() {
        let r = parse("version: 2.0.1\nfiles:\n  - url: a.exe\n    sha512: zzz\n    size: 1\npath: a.exe\nsha512: abc==\nreleaseDate: 'x'\n").unwrap();
        assert_eq!((r.version.as_str(), r.file.as_str(), r.sha512.as_str()), ("2.0.1", "a.exe", "abc=="));
        assert!(parse("version: 9\npath: ..\\x.exe\nsha512: a").is_none());
        assert!(parse("version: 9\npath: a.msi\nsha512: a").is_none());
        assert!(number("2.0.0") > number("1.9.3") && number("1.10.0") > number("1.9.9") && number("2.0.0") <= number("2.0.0"));
    }
}
