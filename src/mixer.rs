//! マイクとループバックを 1 本の音声にまとめる。
//!
//! 2 つのデバイスは別々のクロックで動き、ループバックは何も再生されていない間はデータが来ない。
//! そこで実時間（壁時計）を基準にし、少し遅らせた位置（LATENCY）までを毎回出力する。
//! 足りない分は無音で埋め、溜まりすぎた分（クロックのずれ）は捨てる。

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::{rms, SampleBuf, SAMPLE_RATE};

/// 取り込みスレッドの揺らぎを吸収するための遅延
const LATENCY_SAMPLES: u64 = SAMPLE_RATE as u64 / 10; // 100ms
/// これ以上溜まったらクロックのずれとみなして捨てる
const MAX_BACKLOG: usize = SAMPLE_RATE as usize * 2 / 5; // 400ms

/// 直近の入力レベル（RMS, f32 のビット列）。画面のメーター用
pub static LEVEL_MIC: AtomicU32 = AtomicU32::new(0);
pub static LEVEL_PC: AtomicU32 = AtomicU32::new(0);

pub fn level(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}

fn take(buf: &SampleBuf, n: usize) -> Vec<i16> {
    let mut b = buf.lock().unwrap();
    if b.len() > n + MAX_BACKLOG {
        let excess = b.len() - n - LATENCY_SAMPLES as usize;
        b.drain(..excess);
    }
    let k = n.min(b.len());
    let mut v: Vec<i16> = b.drain(..k).collect();
    v.resize(n, 0);
    v
}

/// stop が立ったら残りを出して tx を閉じる（受け手はそれをストリーム終了として扱う）
pub fn spawn(mic: SampleBuf, pc: SampleBuf, tx: Sender<Vec<i16>>, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("mixer".into())
        .spawn(move || {
            let start = Instant::now();
            let mut emitted: u64 = 0;
            loop {
                std::thread::sleep(Duration::from_millis(20));
                let stopping = stop.load(Ordering::Relaxed);
                let elapsed = start.elapsed().as_micros() as u64 * SAMPLE_RATE as u64 / 1_000_000;
                let target = if stopping { elapsed } else { elapsed.saturating_sub(LATENCY_SAMPLES) };
                if target > emitted {
                    let n = (target - emitted) as usize;
                    let a = take(&mic, n);
                    let b = take(&pc, n);
                    LEVEL_MIC.store(rms(&a).to_bits(), Ordering::Relaxed);
                    LEVEL_PC.store(rms(&b).to_bits(), Ordering::Relaxed);
                    let mixed: Vec<i16> = a
                        .iter()
                        .zip(&b)
                        .map(|(&x, &y)| (x as i32 + y as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16)
                        .collect();
                    emitted = target;
                    if tx.send(mixed).is_err() {
                        break;
                    }
                }
                if stopping {
                    break;
                }
            }
            LEVEL_MIC.store(0, Ordering::Relaxed);
            LEVEL_PC.store(0, Ordering::Relaxed);
        })
        .expect("mixer thread")
}
