//! Live Caption — Teams / Zoom / Slack などの会議音声（PC の再生音）と自分のマイクを
//! ミックスして Soniox リアルタイム STT に流し、画面に字幕を出しつつ、話者分離つきの
//! Markdown に書き出す。
//!
//! テスト用コマンド（GUI サブシステムなので結果はファイルに出る）:
//!   live-caption.exe --selftest-wav <in.wav> <out.md>    wav を 2 倍速で流して書き出す
//!   live-caption.exe --selftest-live <秒> <out.md>       実際のマイク＋PC音で N 秒記録する
//!   live-caption.exe --selftest-summary <in.md> <out>    書き出し済みの文字起こしの末尾をトピック要約する
//!   live-caption.exe --selftest-minutes <in.md> <out>    書き出し済みの文字起こしから議事録を作る（結果は <out>）

mod audio;
mod config;
mod dict_add;
mod dict_file;
mod minutes;
mod mixer;
mod openrouter;
mod pipeline;
mod prompt_editor;
mod secret;
mod tag_picker;
mod settings_ui;
mod soniox;
mod transcript;
mod tray;
mod ui;
mod util;

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pipeline::{Input, Notice};
use soniox::SessionConfig;
use transcript::Transcript;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("--selftest-wav") if args.len() >= 4 => selftest_wav(&args[2], &args[3]),
        Some("--selftest-live") if args.len() >= 4 => selftest_live(args[2].parse().unwrap_or(10), &args[3]),
        Some("--selftest-summary") if args.len() >= 4 => selftest_summary(&args[2], &args[3]),
        Some("--selftest-minutes") if args.len() >= 4 => selftest_minutes(&args[2], &args[3]),
        // デスクトップのショートカット用アイコン（build.ps1 が呼ぶ）
        Some("--write-icon") if args.len() >= 3 => {
            if let Err(e) = tray::write_ico(std::path::Path::new(&args[2])) {
                util::log(&format!("アイコンを書き出せません: {e}"));
            }
        }
        // 常駐中のインスタンスで「辞書に用語を追加」を開く
        Some("--dict") => {
            if already_running() {
                post_existing(ui::WM_APP_DICT);
            }
        }
        // 常駐中のインスタンスで「置き換え辞書に追加」を開く
        Some("--dict-replace") => {
            if already_running() {
                post_existing_w(ui::WM_APP_DICT, 1);
            }
        }
        // 常駐中のインスタンスの記録を開始・停止する
        Some("--toggle") => {
            if already_running() {
                post_existing(ui::WM_APP_TOGGLE);
            }
        }
        _ => {
            if already_running() {
                show_existing();
                return;
            }
            ui::run();
        }
    }
}

/// 二重起動の判定
fn already_running() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    unsafe {
        let _ = CreateMutexW(None, true, w!("Local\\LiveCaptionSingleton"));
        GetLastError() == ERROR_ALREADY_EXISTS
    }
}

/// 既に常駐しているなら、その字幕ウィンドウを表示させる
fn show_existing() {
    post_existing(ui::WM_APP_SHOW);
}

fn post_existing(msg: u32) {
    post_existing_w(msg, 0);
}

fn post_existing_w(msg: u32, wparam: usize) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
    unsafe {
        if let Ok(h) = FindWindowW(ui::CLASS, None) {
            let _ = PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(0));
        }
    }
}

fn session_config() -> Result<(SessionConfig, config::Dictionary, config::Settings), String> {
    let settings = config::load();
    let api_key = secret::load_api_key().ok_or("APIキーがありません")?;
    let dict = if settings.use_dictionary { config::load_dictionary() } else { Default::default() };
    let cfg = SessionConfig {
        api_key,
        model: settings.model.clone(),
        language_hints: settings.language_hints.clone(),
        terms: dict.terms.clone(),
    };
    Ok((cfg, dict, settings))
}

/// 結果のステータスを <out>.status.txt に書く
fn write_status(out: &str, text: &str) {
    let _ = std::fs::write(format!("{out}.status.txt"), text);
}

fn run_headless(input: Input, out: &str, stop_after: Option<Duration>) -> Result<(), String> {
    let (cfg, dict, settings) = session_config()?;
    let mut tr = Transcript::new(out.into(), settings.model.clone(), dict);
    if settings.filler_removal {
        tr.set_fillers(settings.fillers.clone());
    }
    let t = Arc::new(Mutex::new(tr));
    let (tx, rx) = channel::<Notice>();
    let tx = Mutex::new(tx);
    let notify: pipeline::Notify = Arc::new(move |n| {
        let _ = tx.lock().unwrap().send(n);
    });
    let p = pipeline::start(input, cfg, false, t.clone(), notify);
    let start = Instant::now();
    let mut warns = Vec::new();
    let mut max_mic = 0f32;
    let mut max_pc = 0f32;
    let result = loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Notice::Done { error }) => break error,
            Ok(Notice::Warn(w)) => warns.push(w),
            Ok(Notice::Update) => {}
            Err(_) => {}
        }
        max_mic = max_mic.max(mixer::level(&mixer::LEVEL_MIC));
        max_pc = max_pc.max(mixer::level(&mixer::LEVEL_PC));
        if let Some(d) = stop_after {
            if start.elapsed() >= d && !p.stopping() {
                p.stop();
            }
        }
        if start.elapsed() > stop_after.unwrap_or(Duration::from_secs(600)) + Duration::from_secs(60) {
            p.cancel();
            break Some("タイムアウト".into());
        }
    };
    let status = format!(
        "result: {}\nwarnings: {:?}\nmax_level_mic: {max_mic:.4}\nmax_level_pc: {max_pc:.4}\nelapsed: {:.1}s\n",
        result.as_deref().unwrap_or("ok"),
        warns,
        start.elapsed().as_secs_f32()
    );
    write_status(out, &status);
    match result {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn selftest_live(secs: u64, out: &str) {
    let mic = config::load().mic_device_id;
    if let Err(e) = run_headless(Input::Live { mic_device_id: mic }, out, Some(Duration::from_secs(secs))) {
        util::log(&format!("selftest-live: {e}"));
    }
}

fn selftest_wav(input: &str, out: &str) {
    let samples = match read_wav_16k_mono(input) {
        Ok(s) => s,
        Err(e) => {
            write_status(out, &format!("result: wav を読めません: {e}\n"));
            return;
        }
    };
    if let Err(e) = run_headless(Input::Pcm { samples, speed: 2.0 }, out, None) {
        util::log(&format!("selftest-wav: {e}"));
    }
}

/// PCM16 の wav を読み、16kHz mono に変換する
fn read_wav_16k_mono(path: &str) -> Result<Vec<i16>, String> {
    let b = std::fs::read(path).map_err(|e| e.to_string())?;
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("RIFF/WAVE ではありません".into());
    }
    let (mut ch, mut rate, mut bits) = (0u16, 0u32, 0u16);
    let mut i = 12;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        let body = &b[i + 8..(i + 8 + len).min(b.len())];
        if id == b"fmt " {
            ch = u16::from_le_bytes([body[2], body[3]]);
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            bits = u16::from_le_bytes([body[14], body[15]]);
        } else if id == b"data" {
            if bits != 16 || ch == 0 {
                return Err(format!("16bit PCM のみ対応 (bits={bits}, ch={ch})"));
            }
            let frames = body.len() / 2 / ch as usize;
            let mut mono = Vec::with_capacity(frames);
            for f in 0..frames {
                let mut acc = 0f32;
                for c in 0..ch as usize {
                    let k = (f * ch as usize + c) * 2;
                    acc += i16::from_le_bytes([body[k], body[k + 1]]) as f32 / 32768.0;
                }
                mono.push(acc / ch as f32);
            }
            let mut out = Vec::new();
            audio::Resampler::default().push(&mono, rate, &mut out);
            return Ok(out);
        }
        i += 8 + len + (len & 1);
    }
    Err("data チャンクがありません".into())
}

/// 書き出し済みの文字起こし（Markdown）の末尾を要約して <out> に書く（OpenRouter の疎通確認用）
fn selftest_summary(input: &str, out: &str) {
    let text = match std::fs::read_to_string(input) {
        Ok(t) => t,
        Err(e) => {
            let _ = std::fs::write(out, format!("result: 読めません: {e}
"));
            return;
        }
    };
    let chars: Vec<char> = text.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(12_000)..].iter().collect();
    let settings = config::load();
    let result = match openrouter::load_key() {
        None => "result: APIキーが未設定
".to_string(),
        Some(key) => {
            let start = Instant::now();
            match openrouter::summarize(&key, &settings.summary_model, &tail, None) {
                Ok(s) => format!(
                    "result: ok
model: {}
elapsed: {:.1}s
topic: {}
{}
",
                    settings.summary_model,
                    start.elapsed().as_secs_f32(),
                    s.topic,
                    s.lines.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("
")
                ),
                Err(e) => format!("result: {e}
"),
            }
        }
    };
    let _ = std::fs::write(out, result);
}

/// 書き出し済みの文字起こしから議事録を作り、結果を <out> に書く（議事録そのものは設定どおりの場所に保存される）
fn selftest_minutes(input: &str, out: &str) {
    let start = Instant::now();
    let model = config::load().minutes_model;
    let text = match minutes::generate(std::path::Path::new(input)) {
        Ok(p) => format!("result: ok
model: {model}
elapsed: {:.1}s
minutes: {}
", start.elapsed().as_secs_f32(), p.display()),
        Err(e) => format!("result: {e}
"),
    };
    let _ = std::fs::write(out, text);
}
