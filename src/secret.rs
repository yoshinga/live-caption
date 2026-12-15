//! Soniox の APIキー。次の順に探す:
//! 1. 環境変数 SONIOX_API_KEY
//! 2. 設定画面で保存したキー（%APPDATA%\live-caption\soniox.bin、DPAPI・CurrentUser で暗号化）

use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

use crate::util::{app_dir, log};

const ENTROPY: &[u8] = b"live-caption/soniox-key/v1";

fn key_path() -> std::path::PathBuf {
    app_dir().join("soniox.bin")
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
}

fn env_key() -> Option<String> {
    let k = std::env::var("SONIOX_API_KEY").ok()?;
    let k = k.trim();
    (!k.is_empty()).then(|| k.to_string())
}

/// キーを暗号化して保存する
pub fn save_key(key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("キーが空です".into());
    }
    unsafe {
        let input = blob(key.as_bytes());
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(&input, None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            .map_err(|e| format!("暗号化に失敗しました: {e}"))?;
        let enc = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        std::fs::write(key_path(), enc).map_err(|e| format!("保存できません: {e}"))
    }
}

pub fn delete_key() {
    let _ = std::fs::remove_file(key_path());
}

fn decrypt_file(path: &std::path::Path, entropy: &[u8]) -> Option<String> {
    let enc = std::fs::read(path).ok()?;
    unsafe {
        let input = blob(&enc);
        let entropy = blob(entropy);
        let mut out = CRYPT_INTEGER_BLOB::default();
        if let Err(e) = CryptUnprotectData(&input, None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out) {
            log(&format!("APIキーの復号に失敗: {e}"));
            return None;
        }
        let mut plain = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        // 復号した平文の領域を消してから解放する
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        let s = String::from_utf8(plain.clone()).ok();
        plain.iter_mut().for_each(|b| *b = 0);
        s.filter(|k| !k.trim().is_empty()).map(|k| k.trim().to_string())
    }
}

/// どこから読んだキーか
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeySource {
    Env,
    Saved,
}

fn load_with_source() -> Option<(String, KeySource)> {
    if let Some(k) = env_key() {
        return Some((k, KeySource::Env));
    }
    decrypt_file(&key_path(), ENTROPY).map(|k| (k, KeySource::Saved))
}

pub fn load_api_key() -> Option<String> {
    load_with_source().map(|(k, _)| k)
}

/// 設定画面に出す状態（キーの末尾 4 文字と、どこから読んだか）
pub fn key_status() -> Option<(String, KeySource)> {
    let (k, src) = load_with_source()?;
    let tail: String = k.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    Some((tail, src))
}
