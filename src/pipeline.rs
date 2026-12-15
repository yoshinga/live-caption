//! 1 回の記録（開始〜停止）。取り込み 2 本 → ミキサー → Soniox → Transcript をつなぐ。
//! Soniox との接続が切れたら、同じ音声の受信口のまま自動で接続し直す。
//! wait で始めると、release() で接続の設定が届くまで（タグを選ぶまで）音声をためておき、
//! 届いたらその設定（タグの辞書の用語など）で接続して、ためた分から送る。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::audio::{self, Source, SAMPLE_RATE};
use crate::mixer;
use crate::soniox::{self, NetEvent, Outcome, SessionConfig};
use crate::transcript::Transcript;
use crate::util::log;

pub enum Notice {
    /// 文字起こしが更新された
    Update,
    /// 一時的な問題（記録は続いている）
    Warn(String),
    /// 記録が終わった（error があれば異常終了）
    Done { error: Option<String> },
}

pub type Notify = Arc<dyn Fn(Notice) + Send + Sync>;

pub enum Input {
    /// マイク（空文字 = 既定）＋既定の再生デバイスのループバック
    Live { mic_device_id: String },
    /// テスト用: 16kHz mono の音声を speed 倍速で流す
    Pcm { samples: Vec<i16>, speed: f32 },
}

pub struct Pipeline {
    stop: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    /// 接続の設定が届くのを待っている間は None ではない入れ物。release() で入れる
    slot: Arc<Mutex<Option<SessionConfig>>>,
    connecting: Arc<AtomicBool>,
    pub started: Instant,
}

impl Pipeline {
    /// 録音を止め、残りが確定するのを待ってから Done を通知する
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    /// 確定を待たずに打ち切る
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    /// 接続の設定を渡して、Soniox への接続を始めさせる（2 回目以降は無視）
    pub fn release(&self, cfg: SessionConfig) {
        if !self.connecting.load(Ordering::Relaxed) {
            *self.slot.lock().unwrap() = Some(cfg);
        }
    }
    /// まだ接続の設定を待っているか（音声はためている）
    pub fn waiting(&self) -> bool {
        !self.connecting.load(Ordering::Relaxed)
    }
}

fn spawn_input(input: Input, tx: Sender<Vec<i16>>, stop: Arc<AtomicBool>, notify: Notify, transcript: Arc<Mutex<Transcript>>) {
    match input {
        Input::Live { mic_device_id } => {
            let mic: audio::SampleBuf = Arc::new(Mutex::new(VecDeque::new()));
            let pc: audio::SampleBuf = Arc::new(Mutex::new(VecDeque::new()));
            for (src, buf, id) in [(Source::Mic, mic.clone(), mic_device_id), (Source::Loopback, pc.clone(), String::new())] {
                let n = notify.clone();
                let t = transcript.clone();
                audio::spawn(src, id, buf, stop.clone(), move |e| {
                    log(&e);
                    t.lock().unwrap().note(&e);
                    n(Notice::Warn(e));
                });
            }
            mixer::spawn(mic, pc, tx, stop);
        }
        Input::Pcm { samples, speed } => {
            std::thread::spawn(move || {
                let chunk = SAMPLE_RATE as usize / 10;
                let wait = Duration::from_secs_f32(0.1 / speed.max(0.1));
                for c in samples.chunks(chunk) {
                    if stop.load(Ordering::Relaxed) || tx.send(c.to_vec()).is_err() {
                        break;
                    }
                    std::thread::sleep(wait);
                }
                // 末尾の語が確定するよう、少し無音を足す
                let _ = tx.send(vec![0; SAMPLE_RATE as usize]);
            });
        }
    }
}

/// 記録を始める。wait なら release() されるまで接続せずに音声をためる
/// （その前に停止されたら cfg のまま接続して、ためた分を文字起こしする）
pub fn start(input: Input, cfg: SessionConfig, wait: bool, transcript: Arc<Mutex<Transcript>>, notify: Notify) -> Pipeline {
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = Arc::new(AtomicBool::new(false));
    let slot = Arc::new(Mutex::new(if wait { None } else { Some(cfg.clone()) }));
    let connecting = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel::<Vec<i16>>();
    spawn_input(input, tx, stop.clone(), notify.clone(), transcript.clone());

    let c2 = cancel.clone();
    let s2 = stop.clone();
    let slot2 = slot.clone();
    let connecting2 = connecting.clone();
    std::thread::Builder::new()
        .name("soniox".into())
        .spawn(move || {
            transcript.lock().unwrap().save();
            // 接続の設定が届くまで待つ（音声は rx にたまっていく）
            let cfg = loop {
                if let Some(c) = slot2.lock().unwrap().take() {
                    break c;
                }
                if s2.load(Ordering::Relaxed) || c2.load(Ordering::Relaxed) {
                    break cfg;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            connecting2.store(true, Ordering::Relaxed);
            notify(Notice::Update);
            let mut offset_samples: u64 = 0;
            let mut failures = 0u32;
            let mut last_save = Instant::now();
            let error = loop {
                let offset_ms = offset_samples * 1000 / SAMPLE_RATE as u64;
                let r = soniox::run(&cfg, &rx, &c2, offset_ms, |ev| {
                    let NetEvent::Tokens { finals, nonfinal } = ev;
                    let mut t = transcript.lock().unwrap();
                    t.add_finals(&finals);
                    t.set_nonfinal(nonfinal);
                    if t.dirty && last_save.elapsed() > Duration::from_secs(3) {
                        t.save();
                        last_save = Instant::now();
                    }
                    drop(t);
                    notify(Notice::Update);
                });
                offset_samples += r.samples_sent;
                match r.outcome {
                    Outcome::Finished | Outcome::Cancelled => break None,
                    Outcome::Error { msg, fatal } => {
                        log(&format!("Soniox: {msg}"));
                        // 30 秒以上続いていた接続の切断は連続失敗に数えない
                        if r.samples_sent > SAMPLE_RATE as u64 * 30 {
                            failures = 0;
                        }
                        failures += 1;
                        if fatal || s2.load(Ordering::Relaxed) || failures > 5 {
                            break Some(msg);
                        }
                        notify(Notice::Warn(format!("{msg} — 接続し直しています")));
                        let until = Instant::now() + Duration::from_secs(2 * failures as u64);
                        while Instant::now() < until && !c2.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        if c2.load(Ordering::Relaxed) {
                            break None;
                        }
                        transcript.lock().unwrap().mark_reconnect(&msg);
                    }
                }
            };
            {
                let mut t = transcript.lock().unwrap();
                if let Some(e) = &error {
                    t.note(&format!("エラーで停止しました: {e}"));
                }
                t.finish();
                t.save();
            }
            notify(Notice::Done { error });
        })
        .expect("soniox thread");

    Pipeline { stop, cancel, slot, connecting, started: Instant::now() }
}
