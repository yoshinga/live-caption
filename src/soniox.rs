//! Soniox リアルタイム STT（WebSocket）クライアント。話者分離を有効にし、
//! エンドポイント検出は使わない（話者分離の精度が落ちるため）。
//! 1 回の接続 = run() 1 回。切れたら呼び出し側が同じ受信口で run() をやり直す。

use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::audio::SAMPLE_RATE;

const URL: &str = "wss://stt-rt.soniox.com/transcribe-websocket";

#[derive(Clone)]
pub struct SessionConfig {
    pub api_key: String,
    pub model: String,
    pub language_hints: Vec<String>,
    pub terms: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub text: String,
    /// Soniox の話者番号（"1", "2", …）。接続ごとに振り直される
    pub speaker: Option<String>,
    /// 記録開始からの位置（ミリ秒。再接続をまたいでも通しの値）
    pub start_ms: u64,
    pub end_ms: u64,
}

pub enum NetEvent {
    /// 今回新たに確定したトークンと、現在の未確定トークン全体
    Tokens { finals: Vec<Token>, nonfinal: Vec<Token> },
}

pub enum Outcome {
    /// ストリーム終了を送り、残りが全部確定した
    Finished,
    /// cancel が立った
    Cancelled,
    /// fatal = true ならやり直しても無駄（APIキー不正など）
    Error { msg: String, fatal: bool },
}

pub struct RunResult {
    /// この接続で送った音声サンプル数（再接続時のタイムスタンプ補正に使う）
    pub samples_sent: u64,
    pub outcome: Outcome,
}

type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

fn connect(api_key: &str) -> Result<Ws, (String, bool)> {
    let mut req = URL.into_client_request().map_err(|e| (e.to_string(), true))?;
    let auth = HeaderValue::from_str(&format!("Bearer {api_key}"))
        .map_err(|_| ("APIキーに使えない文字が含まれています".to_string(), true))?;
    req.headers_mut().insert("Authorization", auth);
    match tungstenite::connect(req) {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::Error::Http(resp)) => Err(match resp.status().as_u16() {
            401 | 403 => ("APIキーが無効です".into(), true),
            402 => ("Soniox の残高・プランを確認してください (402)".into(), true),
            429 => ("リクエストが多すぎます (429)".into(), false),
            s => (format!("接続が拒否されました (HTTP {s})"), false),
        }),
        Err(e) => Err((format!("Soniox に接続できません: {e}"), false)),
    }
}

fn set_nonblocking(ws: &mut Ws) {
    let tcp = match ws.get_mut() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::NativeTls(s) => s.get_mut(),
        _ => return,
    };
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_nonblocking(true);
}

fn start_message(cfg: &SessionConfig) -> String {
    let mut msg = json!({
        "model": cfg.model,
        "audio_format": "pcm_s16le",
        "sample_rate": SAMPLE_RATE,
        "num_channels": 1,
        "enable_speaker_diarization": true,
        // 確定までの待ちを最大（既定 4000ms）にして、話者分離に使える文脈を増やす（kanban #1814）
        "max_non_final_tokens_duration_ms": 6000,
        "client_reference_id": "live-caption",
    });
    if !cfg.language_hints.is_empty() {
        msg["language_hints"] = json!(cfg.language_hints);
    }
    if !cfg.terms.is_empty() {
        msg["context"] = json!({ "terms": cfg.terms });
    }
    msg.to_string()
}

fn would_block(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if matches!(io.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

fn server_error(v: &Value) -> Option<(String, bool)> {
    let code = v.get("error_code")?.as_i64().unwrap_or(0);
    let msg = v.get("error_message").and_then(|m| m.as_str()).unwrap_or("");
    Some(match code {
        401 | 402 | 403 => (format!("Soniox エラー {code}: {msg}"), true),
        400 => (format!("Soniox エラー {code}: {msg}"), true),
        _ => (format!("Soniox エラー {code}: {msg}"), false),
    })
}

/// 送信（ノンブロッキング時の WouldBlock は「キューに積まれた」扱い）
fn send(ws: &mut Ws, m: Message) -> Result<(), String> {
    match ws.send(m) {
        Ok(()) => Ok(()),
        Err(e) if would_block(&e) => Ok(()),
        Err(e) => Err(format!("送信に失敗しました: {e}")),
    }
}

pub fn parse_tokens(v: &Value, offset_ms: u64) -> (Vec<Token>, Vec<Token>) {
    let mut finals = Vec::new();
    let mut nonfinal = Vec::new();
    let Some(tokens) = v.get("tokens").and_then(|t| t.as_array()) else { return (finals, nonfinal) };
    for tok in tokens {
        let text = tok.get("text").and_then(|t| t.as_str()).unwrap_or("");
        if text.is_empty() || text == "<end>" || text == "<fin>" {
            continue;
        }
        // 翻訳トークンは使わない
        if tok.get("translation_status").and_then(|s| s.as_str()) == Some("translation") {
            continue;
        }
        let speaker = match tok.get("speaker") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        };
        let t = Token {
            text: text.to_string(),
            speaker,
            start_ms: offset_ms + tok.get("start_ms").and_then(|x| x.as_u64()).unwrap_or(0),
            end_ms: offset_ms + tok.get("end_ms").and_then(|x| x.as_u64()).unwrap_or(0),
        };
        if tok.get("is_final").and_then(|f| f.as_bool()).unwrap_or(false) {
            finals.push(t);
        } else {
            nonfinal.push(t);
        }
    }
    (finals, nonfinal)
}

pub fn run(
    cfg: &SessionConfig,
    rx: &Receiver<Vec<i16>>,
    cancel: &AtomicBool,
    offset_ms: u64,
    mut emit: impl FnMut(NetEvent),
) -> RunResult {
    let mut sent: u64 = 0;
    // 遅れの記録（送った音声の長さと、Soniox が処理し終えた位置の差）。10 秒ごとに app.log へ
    let started = Instant::now();
    let mut last_lag_log = Instant::now();
    let mut proc_ms: u64 = 0;
    let mut max_lag_ms: u64 = 0;
    // 返ってきた文字（確定前を含む）が音声のどこまで進んでいるか（接続の中での位置）
    let mut text_ms: u64 = 0;
    macro_rules! end {
        ($o:expr) => {
            return RunResult { samples_sent: sent, outcome: $o }
        };
    }
    let mut ws = match connect(&cfg.api_key) {
        Ok(ws) => ws,
        Err((msg, fatal)) => end!(Outcome::Error { msg, fatal }),
    };
    set_nonblocking(&mut ws);
    if let Err(msg) = send(&mut ws, Message::Text(start_message(cfg))) {
        end!(Outcome::Error { msg, fatal: false });
    }

    let mut ended = false;
    let mut deadline: Option<Instant> = None;
    let mut last_nonfinal: Vec<Token> = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = ws.close(None);
            let _ = ws.flush();
            end!(Outcome::Cancelled);
        }

        // 溜まった音声をまとめて 1 フレームで送る
        if !ended {
            let mut buf: Vec<u8> = Vec::new();
            loop {
                match rx.try_recv() {
                    Ok(pcm) => {
                        sent += pcm.len() as u64;
                        buf.reserve(pcm.len() * 2);
                        for s in pcm {
                            buf.extend_from_slice(&s.to_le_bytes());
                        }
                        // 再接続直後などに溜まった分は小分けにして送る
                        if buf.len() >= SAMPLE_RATE as usize * 2 {
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        ended = true;
                        break;
                    }
                }
            }
            if !buf.is_empty() {
                if let Err(msg) = send(&mut ws, Message::Binary(buf)) {
                    end!(Outcome::Error { msg, fatal: false });
                }
            }
            if ended {
                // 空のテキストフレーム = ストリーム終了。残りが確定して finished が返る
                if let Err(msg) = send(&mut ws, Message::Text(String::new())) {
                    end!(Outcome::Error { msg, fatal: false });
                }
                deadline = Some(Instant::now() + Duration::from_secs(15));
            }
        }
        match ws.flush() {
            Ok(()) => {}
            Err(e) if would_block(&e) => {}
            Err(e) => end!(Outcome::Error { msg: format!("通信エラー: {e}"), fatal: false }),
        }

        // 受信できるだけ受信
        loop {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                    // 終了後の確定待ちは「応答が途絶えてから」15 秒で打ち切る（送信が先行していると時間がかかる）
                    if deadline.is_some() {
                        deadline = Some(Instant::now() + Duration::from_secs(15));
                    }
                    if let Some((msg, fatal)) = server_error(&v) {
                        end!(Outcome::Error { msg, fatal });
                    }
                    if let Some(p) = v.get("total_audio_proc_ms").and_then(|p| p.as_u64()) {
                        proc_ms = p;
                    }
                    let (finals, nonfinal) = parse_tokens(&v, offset_ms);
                    if let Some(e) = finals.iter().chain(nonfinal.iter()).map(|t| t.end_ms).max() {
                        text_ms = text_ms.max(e.saturating_sub(offset_ms));
                    }
                    if !finals.is_empty() || nonfinal != last_nonfinal {
                        last_nonfinal = nonfinal.clone();
                        emit(NetEvent::Tokens { finals, nonfinal });
                    }
                    if v.get("finished").and_then(|f| f.as_bool()).unwrap_or(false) {
                        let _ = ws.close(None);
                        let _ = ws.flush();
                        end!(Outcome::Finished);
                    }
                }
                Ok(Message::Close(_)) => {
                    if ended {
                        end!(Outcome::Finished);
                    }
                    end!(Outcome::Error { msg: "サーバーが接続を閉じました".into(), fatal: false });
                }
                Ok(_) => {}
                Err(e) if would_block(&e) => break,
                Err(tungstenite::Error::ConnectionClosed) | Err(tungstenite::Error::AlreadyClosed) => {
                    if ended {
                        end!(Outcome::Finished);
                    }
                    end!(Outcome::Error { msg: "接続が切れました".into(), fatal: false });
                }
                Err(e) => end!(Outcome::Error { msg: format!("通信エラー: {e}"), fatal: false }),
            }
        }

        if !ended && last_lag_log.elapsed() >= Duration::from_secs(10) {
            let sent_ms = sent * 1000 / SAMPLE_RATE as u64;
            let lag = sent_ms.saturating_sub(proc_ms);
            max_lag_ms = max_lag_ms.max(lag);
            let wall_ms = started.elapsed().as_millis() as u64;
            crate::util::log(&format!(
                "遅れ: 接続から {:.0}s・送信 {:.1}s・処理済み {:.1}s・差 {:.1}s（最大 {:.1}s）・文字の末尾 {:.1}s",
                wall_ms as f64 / 1000.0,
                sent_ms as f64 / 1000.0,
                proc_ms as f64 / 1000.0,
                lag as f64 / 1000.0,
                max_lag_ms as f64 / 1000.0,
                text_ms as f64 / 1000.0
            ));
            last_lag_log = Instant::now();
        }
        if let Some(d) = deadline {
            if Instant::now() > d {
                end!(Outcome::Error { msg: "確定待ちがタイムアウトしました".into(), fatal: true });
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_speaker_tokens() {
        let v: Value = serde_json::from_str(
            r#"{"tokens":[
                {"text":"こんにちは","start_ms":100,"end_ms":500,"is_final":true,"speaker":"1"},
                {"text":"<end>","is_final":true},
                {"text":"はい","start_ms":900,"end_ms":1100,"is_final":false,"speaker":"2"}
            ]}"#,
        )
        .unwrap();
        let (f, n) = parse_tokens(&v, 1000);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].speaker.as_deref(), Some("1"));
        assert_eq!(f[0].start_ms, 1100);
        assert_eq!(n[0].text, "はい");
        assert_eq!(n[0].speaker.as_deref(), Some("2"));
    }
}
