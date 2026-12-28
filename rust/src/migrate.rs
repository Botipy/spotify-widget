// Przeniesienie zalogowania z wersji Electron: safeStorage = AES-256-GCM ("v10"), klucz w "Local State" zaszyfrowany DPAPI.
use crate::{store::Store, winutil};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use windows::Win32::Security::Cryptography::*;

fn aes_gcm_decrypt(key: &[u8], nonce: &[u8], data: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut hkey = BCRYPT_KEY_HANDLE::default();
        let mut alg = BCRYPT_ALG_HANDLE::default();
        BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_AES_ALGORITHM, None, Default::default()).ok().ok()?;
        let mode: Vec<u8> = "ChainingModeGCM\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut out = vec![0u8; data.len()];
        let mut written = 0u32;
        let ok = BCryptSetProperty(alg.into(), BCRYPT_CHAINING_MODE, &mode, 0).is_ok()
            && BCryptGenerateSymmetricKey(alg, &mut hkey, None, key, 0).is_ok()
            && {
                let info = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
                    cbSize: std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
                    dwInfoVersion: 1,
                    pbNonce: nonce.as_ptr() as *mut u8,
                    cbNonce: nonce.len() as u32,
                    pbTag: tag.as_ptr() as *mut u8,
                    cbTag: tag.len() as u32,
                    ..Default::default()
                };
                BCryptDecrypt(hkey, Some(data), Some((&info as *const BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast()), None, Some(&mut out), &mut written, Default::default()).is_ok()
            };
        if !hkey.is_invalid() {
            let _ = BCryptDestroyKey(hkey);
        }
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        ok.then(|| {
            out.truncate(written as usize);
            out
        })
    }
}

fn electron_decrypt(local_state: &Value, blob: &[u8]) -> Option<String> {
    let wrapped = STANDARD.decode(local_state["os_crypt"]["encrypted_key"].as_str()?).ok()?;
    let key = winutil::unprotect(wrapped.strip_prefix(b"DPAPI")?)?;
    let rest = blob.strip_prefix(b"v10")?;
    if rest.len() < 12 + 16 {
        return None;
    }
    let (nonce, rest) = rest.split_at(12);
    let (data, tag) = rest.split_at(rest.len() - 16);
    String::from_utf8(aes_gcm_decrypt(&key, nonce, data, tag)?).ok()
}

/// Zwraca odszyfrowany token zapisany przez Electrona ("enc:..." albo "raw:...").
pub fn electron_token(store: &Store) -> Option<String> {
    let saved = store.string("refresh");
    if let Some(raw) = saved.strip_prefix("raw:") {
        return Some(raw.to_string());
    }
    let blob = STANDARD.decode(saved.strip_prefix("enc:")?).ok()?;
    let state: Value = serde_json::from_str(&std::fs::read_to_string(store.dir.join("Local State")).ok()?).unwrap_or(json!({}));
    electron_decrypt(&state, &blob)
}
