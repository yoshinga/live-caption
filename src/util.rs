use std::io::Write;
use std::path::PathBuf;

use windows::Win32::System::SystemInformation::GetLocalTime;

/// Rust 文字列 → NUL 終端 UTF-16
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// %APPDATA%\live-caption（なければ作成）
pub fn app_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join("live-caption");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// エラー系のみを小さなログに残す（APIキー・文字起こし本文は書かない）
pub fn log(msg: &str) {
    let path = app_dir().join("app.log");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 512 * 1024 {
            let _ = std::fs::rename(&path, app_dir().join("app.old.log"));
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "[{}] {msg}", now_local().datetime());
    }
}

pub struct LocalTime {
    pub y: u16,
    pub mo: u16,
    pub d: u16,
    pub h: u16,
    pub mi: u16,
    pub s: u16,
}

impl LocalTime {
    /// 2026-11-26 14:03:12
    pub fn datetime(&self) -> String {
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", self.y, self.mo, self.d, self.h, self.mi, self.s)
    }
    /// 14:03:12
    pub fn time(&self) -> String {
        format!("{:02}:{:02}:{:02}", self.h, self.mi, self.s)
    }
    /// ファイル名用 2026-11-26-1403
    pub fn file_stamp(&self) -> String {
        format!("{:04}-{:02}-{:02}-{:02}{:02}", self.y, self.mo, self.d, self.h, self.mi)
    }
}

pub fn now_local() -> LocalTime {
    let t = unsafe { GetLocalTime() };
    LocalTime { y: t.wYear, mo: t.wMonth, d: t.wDay, h: t.wHour, mi: t.wMinute, s: t.wSecond }
}

/// ミリ秒 → mm:ss / h:mm:ss
pub fn fmt_offset(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// ユーザーの「ドキュメント」フォルダ（OneDrive へのリダイレクトも含めて OS に聞く）
pub fn documents_dir() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Documents, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

/// 日本語（かな・漢字・全角記号）かどうか
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3000..=0x303F | 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF |
        0xF900..=0xFAFF | 0xFF00..=0xFFEF)
}

/// Soniox は文の区切りに半角スペースを入れるが、日本語の文字どうしの間では不要なので取り除く。
/// 先頭・末尾のスペースも落とす
pub fn strip_cjk_spaces(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut last: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' {
            let mut j = i;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            let next = chars.get(j).copied();
            let drop = match (last, next) {
                (None, _) | (_, None) => true,
                (Some(a), Some(b)) => is_cjk(a) && is_cjk(b),
            };
            if !drop {
                out.extend(&chars[i..j]);
                last = Some(' ');
            }
            i = j;
            continue;
        }
        out.push(c);
        last = Some(c);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_spaces_between_japanese() {
        assert_eq!(strip_cjk_spaces(" こんにちは 。 今日は Claude の話"), "こんにちは。今日は Claude の話");
        assert_eq!(strip_cjk_spaces("hello world "), "hello world");
    }

    #[test]
    fn formats_offsets() {
        assert_eq!(fmt_offset(5_000), "00:05");
        assert_eq!(fmt_offset(3_725_000), "1:02:05");
    }
}
