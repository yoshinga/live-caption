//! OpenRouter の呼び出し（「いま何の話をしているか」の要約と、議事録の生成 minutes.rs で使う）。
//!
//! APIキーの扱い:
//! - 環境変数 OPENROUTER_API_KEY があればそれを使う
//! - 無ければ %APPDATA%\live-caption\openrouter.bin を DPAPI（CurrentUser・専用の entropy）で復号して使う。
//!   このファイルは同じ Windows ユーザーでしか復号できない。平文はどこにも書かない（settings.json・ログにも出さない）
//! - 入力欄は伏せ字で、保存済みのキーを画面に出すことはしない（末尾 4 文字だけ見せる）

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

use crate::util::{app_dir, log};

const ENTROPY: &[u8] = b"live-caption/openrouter-key/v1";
const URL: &str = "https://openrouter.ai/api/v1/chat/completions";

fn key_path() -> std::path::PathBuf {
    app_dir().join("openrouter.bin")
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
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

pub fn load_key() -> Option<String> {
    if let Ok(k) = std::env::var("OPENROUTER_API_KEY") {
        if !k.trim().is_empty() {
            return Some(k.trim().to_string());
        }
    }
    let enc = std::fs::read(key_path()).ok()?;
    unsafe {
        let input = blob(&enc);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        if let Err(e) = CryptUnprotectData(&input, None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out) {
            log(&format!("OpenRouter のキーを復号できません: {e}"));
            return None;
        }
        let mut plain = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        // 復号した平文の領域を消してから解放する
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        let s = String::from_utf8(plain.clone()).ok();
        plain.iter_mut().for_each(|b| *b = 0);
        s.filter(|k| !k.is_empty())
    }
}

/// 設定画面に出す状態（キーの末尾 4 文字と、環境変数から読んだか）
pub fn key_status() -> Option<(String, bool)> {
    let k = load_key()?;
    let tail: String = k.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    let from_env = std::env::var("OPENROUTER_API_KEY").is_ok_and(|v| !v.trim().is_empty());
    Some((tail, from_env))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    /// いま何について話しているか（1 文）
    pub topic: String,
    /// 要約（数行）
    pub lines: Vec<String>,
}

const SYSTEM_PROMPT: &str = "あなたは会議のライブ要約係です。音声認識で書き起こした会議の発言（誤認識を含む）を読み、\
いま何について話しているかを短く伝えます。\n\
- topic: 直近の発言で、いま話している話題を 1 文で簡潔に（40 字以内。「〜について」「〜の検討」のような体言止めでよい）\n\
- summary: その話題について、ここまでに話された要点を 2〜4 行で（1 行 60 字以内。決まったこと・論点・次の行動があれば優先）\n\
- 書き起こしに無いことは推測で足さない。話者名は書き起こしの表記をそのまま使う\n\
- 出力は JSON だけ: {\"topic\": \"...\", \"summary\": [\"...\", \"...\"]}";

/// モデルに渡す本文。previous は前回の要約（話題の流れをつかむため）
pub fn build_user_prompt(transcript: &str, previous: Option<&Summary>) -> String {
    let mut s = String::new();
    if let Some(p) = previous {
        s.push_str("## 前回の要約（参考）\n");
        s.push_str(&format!("topic: {}\n", p.topic));
        for l in &p.lines {
            s.push_str(&format!("- {l}\n"));
        }
        s.push('\n');
    }
    s.push_str("## 直近の書き起こし（古い順。最後のほうが「いま」）\n");
    s.push_str(transcript);
    s
}

/// モデルの返答から要約を取り出す（```json で囲まれていても、前後に文があっても読む）
pub fn parse_summary(content: &str) -> Result<Summary, String> {
    let start = content.find('{');
    let end = content.rfind('}');
    let v: Value = match (start, end) {
        (Some(a), Some(b)) if a < b => serde_json::from_str(&content[a..=b]).map_err(|e| format!("返答を読めません: {e}"))?,
        _ => return Err("返答に JSON がありません".into()),
    };
    let topic = v["topic"].as_str().unwrap_or("").trim().to_string();
    let lines: Vec<String> = match &v["summary"] {
        Value::Array(a) => a.iter().filter_map(|x| x.as_str()).map(|x| x.trim().trim_start_matches(['-', '・', '•']).trim().to_string()).collect(),
        Value::String(s) => s.lines().map(|x| x.trim().trim_start_matches(['-', '・', '•']).trim().to_string()).collect(),
        _ => Vec::new(),
    };
    let lines: Vec<String> = lines.into_iter().filter(|l| !l.is_empty()).collect();
    if topic.is_empty() {
        return Err("返答に topic がありません".into());
    }
    Ok(Summary { topic, lines })
}

pub(crate) fn agent(timeout_secs: u64) -> Result<ureq::Agent, String> {
    let tls = native_tls::TlsConnector::new().map_err(|e| format!("TLS の準備に失敗: {e}"))?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(tls))
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(timeout_secs))
        .build())
}

/// チャット補完を 1 回呼んで本文を返す（ブロックする。別スレッドから呼ぶ）。
/// what はエラーやログに出す用途名（「トピック要約」「議事録」）
pub fn chat(key: &str, model: &str, system: &str, user: &str, max_tokens: u32, timeout_secs: u64, what: &str) -> Result<String, String> {
    let body = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
        "temperature": 0.3,
        "max_tokens": max_tokens,
        // 推論はさせない。exclude: true は推論を返答から外すだけで、推論そのものは止まらない。
        // 推論が max_tokens を使い切ると本文が空のまま返る（「返答に JSON がありません」の原因）
        "reasoning": {"enabled": false},
    });
    let resp = agent(timeout_secs)?
        .post(URL)
        .set("Authorization", &format!("Bearer {key}"))
        .set("Content-Type", "application/json")
        .set("X-Title", "Live Caption")
        .send_json(body);
    let v: Value = match resp {
        Ok(r) => r.into_json().map_err(|e| format!("返答を読めません: {e}"))?,
        Err(ureq::Error::Status(code, r)) => {
            // エラー本文の message だけを出す（キーは含まれない）
            let msg = r
                .into_json::<Value>()
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(|s| s.to_string()))
                .unwrap_or_default();
            return Err(match code {
                401 => "OpenRouter の APIキーが無効です（設定 →「トピック要約」で入れ直す）".into(),
                402 => "OpenRouter のクレジットが足りません".into(),
                _ => format!("OpenRouter エラー {code}: {msg}"),
            });
        }
        Err(e) => return Err(format!("OpenRouter に接続できません: {}", e.kind())),
    };
    let choice = &v["choices"][0];
    let content = choice["message"]["content"].as_str().unwrap_or("");
    let finish = choice["finish_reason"].as_str().unwrap_or("");
    let r = if finish == "length" {
        Err("出力が上限で途切れました".to_string())
    } else if content.trim().is_empty() {
        Err("返答が空でした".to_string())
    } else {
        Ok(content.to_string())
    };
    if r.is_err() {
        // 原因を追えるように返答の形だけを残す（本文は会議の内容なので書かない）
        log(&format!("{what}の返答: {}", response_shape(&v)));
    }
    r
}

/// 要約を 1 回作る（ブロックする。別スレッドから呼ぶ）
pub fn summarize(key: &str, model: &str, transcript: &str, previous: Option<&Summary>) -> Result<Summary, String> {
    // 推論を止めれば 100〜200 トークンで足りる。止められないプロバイダに当たっても途切れないよう余裕を持たせる
    let content = chat(key, model, SYSTEM_PROMPT, &build_user_prompt(transcript, previous), 2000, 90, "トピック要約")?;
    let r = parse_summary(&content);
    if let Err(e) = &r {
        log(&format!("トピック要約の返答を読めません: {e}（本文 {} 文字）", content.chars().count()));
    }
    r
}

/// 失敗時のログ用。finish_reason・使ったトークン数・本文の長さ・プロバイダだけを並べる
fn response_shape(v: &Value) -> String {
    let c = &v["choices"][0];
    let u = &v["usage"];
    format!(
        "model={} provider={} finish_reason={} native_finish_reason={} completion_tokens={} reasoning_tokens={} content_chars={}",
        v["model"].as_str().unwrap_or("?"),
        v["provider"].as_str().unwrap_or("?"),
        c["finish_reason"].as_str().unwrap_or("?"),
        c["native_finish_reason"].as_str().unwrap_or("?"),
        u["completion_tokens"].as_u64().map_or("?".into(), |n| n.to_string()),
        u["completion_tokens_details"]["reasoning_tokens"].as_u64().map_or("?".into(), |n| n.to_string()),
        c["message"]["content"].as_str().map_or(0, |s| s.chars().count()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_fenced_json() {
        let s = parse_summary("```json\n{\"topic\": \"リリース日の調整\", \"summary\": [\"- 12/10 で合意\", \"QA は来週\"]}\n```").unwrap();
        assert_eq!(s.topic, "リリース日の調整");
        assert_eq!(s.lines, vec!["12/10 で合意", "QA は来週"]);
        let s = parse_summary("{\"topic\":\"a\",\"summary\":\"・x\\n・y\"}").unwrap();
        assert_eq!(s.lines, vec!["x", "y"]);
        assert!(parse_summary("わかりません").is_err());
        assert!(parse_summary("{\"summary\": []}").is_err());
    }

    #[test]
    fn response_shape_omits_content() {
        let v = json!({
            "model": "m", "provider": "P",
            "choices": [{"finish_reason": "length", "native_finish_reason": "length", "message": {"content": "秘密の会議内容"}}],
            "usage": {"completion_tokens": 800, "completion_tokens_details": {"reasoning_tokens": 800}},
        });
        let s = response_shape(&v);
        assert!(s.contains("finish_reason=length") && s.contains("reasoning_tokens=800") && s.contains("content_chars=7"));
        assert!(!s.contains("秘密"));
    }

    #[test]
    fn prompt_includes_previous() {
        let prev = Summary { topic: "前の話".into(), lines: vec!["要点".into()] };
        let p = build_user_prompt("[00:10] 田中: こんにちは", Some(&prev));
        assert!(p.contains("topic: 前の話") && p.contains("- 要点") && p.ends_with("こんにちは"));
    }
}
