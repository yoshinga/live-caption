//! WASAPI 共有モードでの取り込み。マイク（自分の声）と、既定の再生デバイスのループバック
//! （Teams / Zoom / Slack など PC から出ている音）の 2 系統を、16kHz / mono / s16 に変換して
//! それぞれのバッファへ積む。ミックスは mixer.rs が行う。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::{GUID, PCWSTR};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::*;

use crate::util::wide;

pub const SAMPLE_RATE: u32 = 16_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// 自分の声（イヤホンのマイク）
    Mic,
    /// PC の再生音（相手の声）
    Loopback,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Mic => "マイク",
            Source::Loopback => "PCの音",
        }
    }
}

pub type SampleBuf = Arc<Mutex<VecDeque<i16>>>;

/// 取り込みスレッドを起動。stop が立つと終了する。失敗したら on_error を呼ぶ
pub fn spawn(
    source: Source,
    device_id: String,
    buf: SampleBuf,
    stop: Arc<AtomicBool>,
    on_error: impl Fn(String) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(format!("capture-{source:?}"))
        .stack_size(256 * 1024)
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Err(e) = capture_loop(source, &device_id, &buf, &stop) {
                on_error(format!("{}を開けませんでした: {e}", source.label()));
            }
            CoUninitialize();
        })
        .expect("capture thread")
}

enum SrcFormat {
    /// OS が 16kHz/mono/s16 に変換済み
    Native,
    Float { channels: usize, rate: u32 },
    Int16 { channels: usize, rate: u32 },
    Int32 { channels: usize, rate: u32 },
}

unsafe fn capture_loop(source: Source, device_id: &str, buf: &SampleBuf, stop: &AtomicBool) -> windows::core::Result<()> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = match source {
        Source::Loopback => en.GetDefaultAudioEndpoint(eRender, eConsole)?,
        Source::Mic if device_id.is_empty() => en.GetDefaultAudioEndpoint(eCapture, eCommunications)
            .or_else(|_| en.GetDefaultAudioEndpoint(eCapture, eConsole))?,
        Source::Mic => {
            let w = wide(device_id);
            match en.GetDevice(PCWSTR(w.as_ptr())) {
                Ok(d) => d,
                Err(_) => en.GetDefaultAudioEndpoint(eCapture, eConsole)?,
            }
        }
    };
    let base_flags = if source == Source::Loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };

    let buffer_100ns: i64 = 10_000_000; // 1 秒
    let mut client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let want = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let fmt = match client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        base_flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        buffer_100ns,
        0,
        &want,
        None,
    ) {
        Ok(()) => SrcFormat::Native,
        Err(_) => {
            // 一度 Initialize に失敗したクライアントは使えないので取り直す
            client = device.Activate(CLSCTX_ALL, None)?;
            let mix = client.GetMixFormat()?;
            let f = describe(&*mix);
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, base_flags, buffer_100ns, 0, mix, None)?;
            CoTaskMemFree(Some(mix as *const _));
            f.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?
        }
    };

    let cap: IAudioCaptureClient = client.GetService()?;
    client.Start()?;

    let mut resampler = Resampler::default();
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(10));
        let mut out: Vec<i16> = Vec::with_capacity(640);
        loop {
            let n = cap.GetNextPacketSize()?;
            if n == 0 {
                break;
            }
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
            convert(&fmt, data, frames as usize, silent, &mut resampler, &mut out);
            cap.ReleaseBuffer(frames)?;
        }
        if !out.is_empty() {
            let mut b = buf.lock().unwrap();
            b.extend(out);
            // ミキサーが止まっていても膨らみ続けないように（10 秒）
            let max = SAMPLE_RATE as usize * 10;
            if b.len() > max {
                let excess = b.len() - max;
                b.drain(..excess);
            }
        }
    }
    let _ = client.Stop();
    Ok(())
}

fn describe(f: &WAVEFORMATEX) -> Option<SrcFormat> {
    let channels = f.nChannels as usize;
    let rate = f.nSamplesPerSec;
    let tag = f.wFormatTag as u32;
    let sub: Option<GUID> = if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = unsafe { &*(f as *const WAVEFORMATEX as *const WAVEFORMATEXTENSIBLE) };
        Some(ext.SubFormat)
    } else {
        None
    };
    let is_float = tag == 3 /* WAVE_FORMAT_IEEE_FLOAT */ || sub == Some(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
    let is_pcm = tag == WAVE_FORMAT_PCM || sub == Some(KSDATAFORMAT_SUBTYPE_PCM);
    match (is_float, is_pcm, f.wBitsPerSample) {
        (true, _, 32) => Some(SrcFormat::Float { channels, rate }),
        (_, true, 16) => Some(SrcFormat::Int16 { channels, rate }),
        (_, true, 32) => Some(SrcFormat::Int32 { channels, rate }),
        _ => None,
    }
}

/// 線形補間による簡易リサンプラ（音声認識用途には十分）
#[derive(Default)]
pub struct Resampler {
    pos: f64,
    prev: f32,
}

impl Resampler {
    pub fn push(&mut self, input: &[f32], rate: u32, out: &mut Vec<i16>) {
        if input.is_empty() {
            return;
        }
        let step = rate as f64 / SAMPLE_RATE as f64;
        // pos は input[0] 基準の位置。-1 は直前ブロック末尾のサンプル(prev)
        let last = input.len() as f64 - 1.0;
        while self.pos < last {
            let i = self.pos.floor() as isize;
            let frac = (self.pos - i as f64) as f32;
            let a = if i < 0 { self.prev } else { input[i as usize] };
            let b = input[(i + 1) as usize];
            let v = a + (b - a) * frac;
            out.push((v.clamp(-1.0, 1.0) * 32767.0) as i16);
            self.pos += step;
        }
        self.pos -= input.len() as f64;
        self.prev = *input.last().unwrap();
    }
}

unsafe fn convert(fmt: &SrcFormat, data: *const u8, frames: usize, silent: bool, rs: &mut Resampler, out: &mut Vec<i16>) {
    if let SrcFormat::Native = fmt {
        if silent {
            out.extend(std::iter::repeat(0).take(frames));
        } else {
            out.extend_from_slice(std::slice::from_raw_parts(data as *const i16, frames));
        }
        return;
    }
    let (channels, rate) = match *fmt {
        SrcFormat::Float { channels, rate } | SrcFormat::Int16 { channels, rate } | SrcFormat::Int32 { channels, rate } => {
            (channels.max(1), rate)
        }
        SrcFormat::Native => unreachable!(),
    };
    let mut mono = vec![0f32; frames];
    if !silent {
        for (f, m) in mono.iter_mut().enumerate() {
            let mut acc = 0f32;
            for c in 0..channels {
                let i = f * channels + c;
                acc += match *fmt {
                    SrcFormat::Float { .. } => *(data as *const f32).add(i),
                    SrcFormat::Int16 { .. } => *(data as *const i16).add(i) as f32 / 32768.0,
                    SrcFormat::Int32 { .. } => *(data as *const i32).add(i) as f32 / 2147483648.0,
                    SrcFormat::Native => 0.0,
                };
            }
            *m = acc / channels as f32;
        }
    }
    rs.push(&mono, rate, out);
}

pub fn rms(s: &[i16]) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    let sum: f64 = s.iter().map(|&v| (v as f64) * (v as f64)).sum();
    ((sum / s.len() as f64).sqrt() / 32768.0) as f32
}

/// 有効な録音デバイスの一覧（ID, 表示名）。設定画面のマイク選択に使う
pub fn list_capture_devices() -> Vec<(String, String)> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Variant::VT_LPWSTR;
    let mut out = Vec::new();
    unsafe {
        let inited = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let r = (|| -> windows::core::Result<()> {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let col = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
            for i in 0..col.GetCount()? {
                let dev = col.Item(i)?;
                let idp = dev.GetId()?;
                let id = idp.to_string().unwrap_or_default();
                CoTaskMemFree(Some(idp.0 as *const _));
                let mut name = String::new();
                if let Ok(store) = dev.OpenPropertyStore(STGM_READ) {
                    if let Ok(mut pv) = store.GetValue(&PKEY_Device_FriendlyName) {
                        if pv.Anonymous.Anonymous.vt == VT_LPWSTR {
                            name = pv.Anonymous.Anonymous.Anonymous.pwszVal.to_string().unwrap_or_default();
                        }
                        let _ = PropVariantClear(&mut pv);
                    }
                }
                if name.is_empty() {
                    name = id.clone();
                }
                out.push((id, name));
            }
            Ok(())
        })();
        if let Err(e) = r {
            crate::util::log(&format!("録音デバイスの一覧を取れません: {e}"));
        }
        if inited {
            CoUninitialize();
        }
    }
    out
}

#[cfg(test)]
mod device_tests {
    /// 実機のデバイスを読むので既定では走らせない（cargo test -- --ignored --nocapture）
    #[test]
    #[ignore]
    fn lists_capture_devices() {
        let d = super::list_capture_devices();
        for (id, name) in &d {
            println!("{name}\t{id}");
        }
        assert!(!d.is_empty());
    }
}
