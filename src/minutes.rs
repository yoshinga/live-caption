//! 議事録の生成。記録を止めて文字起こしを保存したあと、OpenRouter（既定 deepseek/deepseek-v4.1-flash）で
//! Markdown の議事録を作り、`<文字起こしのファイル名> 議事録.md` に書き出す。
//!
//! - 指示（プロンプト）は %APPDATA%\live-caption\minutes_prompt.md。無ければ DEFAULT_PROMPT を使う。
//!   設定画面の「議事録」→「編集…」で開く簡易エディタ（prompt_editor.rs）から書き換えられる
//! - プロンプトには差し込み項目 {{会議名}} {{日付}} {{日時}} {{参加者}} {{文字起こし元}} {{用語集}} {{文字起こし}} を書ける。
//!   値は書き出し済みの文字起こし（Markdown）の見出しから取る。{{文字起こし}} が無いプロンプトなら末尾に付け足す
//! - 保存先は settings.json の minutes_dir。空なら文字起こしと同じフォルダ
//! - 文字起こしにタグが付いていれば、そのタグの設定（tag_profiles）のプロンプト・保存先・モデル・辞書を使う

use std::path::{Path, PathBuf};

use crate::config::{self, Settings};
use crate::openrouter;
use crate::util::app_dir;

pub const DEFAULT_PROMPT: &str = r#"# 指示
あなたは会議の議事録作成者です。以下の文字起こしから、Markdown 形式の議事録を作成してください。
目的は「読んだ人が、何が決まり、誰がいつまでに何をするかを 30 秒でつかめること」です。

# 会議情報
- 会議名: {{会議名}}
- 日時: {{日時}}
- 参加者（文字起こしの話者表記）: {{参加者}}
- 文字起こし元: {{文字起こし元}}
- 用語集（固有名詞・専門用語）: {{用語集}}

# 作成ルール
1. 結論を先に書く。会話の順ではなく、論点ごとに整理し直す。
2. 発言・決定などの事実と、あなたの解釈・補足を分ける。解釈には「（補足）」と付ける。
3. 推測で埋めない。話者が分からない、数値が聞き取れない、意味が通らない箇所は `（要確認: 理由）` と書いて残す。
4. 文字起こしの誤変換は文脈と用語集から直す。自信がないものは `（要確認）` を付ける。
5. 数字・日付・固有名詞は原文どおりに残し、丸めない。
6. 「〜ですかね」「いいと思います」のような曖昧な同意は、決定事項にしない。明確な合意があったものだけを決定事項にし、それ以外は未決事項に入れる。
7. ToDo は「誰が・何を・いつまでに」をそろえる。決まっていない項目は「担当未定」「期限未定」と書く。
8. 雑談・言い直し・同じ話の繰り返しは省く。ただし、決定の理由や退けた案とその理由は残す。
9. 人名には「さん」を付ける。「話者1」のような話者表記は、文字起こしから名前が分かる場合だけ名前に置き換え、分からなければそのまま使う。
10. 文字起こしにない情報を足さない。会議の目的は文字起こしから読み取れる範囲で書き、分からなければ「不明」と書く。

# 出力フォーマット（見出しの構成は変えない。議事録の Markdown だけを出力し、全体を ``` で囲まない）
# {{会議名}} 議事録 {{日付}}

- 日時:
- 参加者:
- 目的:
- 文字起こし元: {{文字起こし元}}

## 要約
（3〜5 行。決定事項と次の一手を必ず含める）

## 決定事項
- （条件付きの決定は、その条件も書く）

## ToDo
- [ ] 担当: ／ 内容: ／ 期限:

## 未決事項・持ち越し
- 論点: ／ 現状: ／ 次回の担当:

## 論点ごとの議論
### 論点1: （タイトル）
- 結論:
- 理由:
- 出た案と、退けた理由:
- 主な発言（要旨）:

## 要確認リスト
- （本文中の `（要確認）` をすべてここにも集め、どの箇所かを書く）

# 出力前のセルフチェック
出力の前に次の点を確認し、満たしていなければ修正してください（チェック結果そのものは出力しない）。
- 決定事項はすべて、文字起こしに明確な合意の根拠がある
- ToDo はすべて「担当・内容・期限」の 3 つがそろっている（未定の場合はそう書いてある）
- 要約だけを読んで、決定事項と次の一手が分かる
- 文字起こしにない情報を足していない

# 文字起こし
<transcript>
{{文字起こし}}
</transcript>
"#;

const SYSTEM_PROMPT: &str = "あなたは会議の議事録作成者です。ユーザーの指示に従い、議事録の Markdown だけを出力します。前置きや説明は書きません。";

/// 差し込み項目の一覧（エディタの案内にも出す）
pub const PLACEHOLDERS: [(&str, &str); 7] = [
    ("{{会議名}}", "タグ（無ければ「（未設定）」）"),
    ("{{日付}}", "記録を始めた日 YYYY-MM-DD"),
    ("{{日時}}", "開始〜終了"),
    ("{{参加者}}", "話者の表記（名前を付けていればその名前）"),
    ("{{文字起こし元}}", "文字起こしのファイル名"),
    ("{{用語集}}", "辞書の用語"),
    ("{{文字起こし}}", "文字起こしの本文"),
];

/// モデルに渡す文字起こしの上限（これを超えたら先頭・末尾を残して中ほどを省く）
const MAX_TRANSCRIPT_CHARS: usize = 200_000;
/// 用語集に入れる用語の上限
const MAX_TERMS: usize = 300;

/// 既定の設定で編集したプロンプトの置き場所
pub fn prompt_path() -> PathBuf {
    app_dir().join("minutes_prompt.md")
}

/// 設定 s で使うプロンプトのファイル（minutes_prompt_path が空なら prompt_path()）
pub fn prompt_path_for(s: &Settings) -> PathBuf {
    match s.minutes_prompt_path.trim() {
        "" => prompt_path(),
        p => PathBuf::from(p),
    }
}

/// プロンプトを読む（ファイルが無い・空なら既定のプロンプト）
pub fn load_prompt_at(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(s) if !s.trim().is_empty() => s.trim_start_matches('\u{feff}').replace("\r\n", "\n"),
        _ => DEFAULT_PROMPT.to_string(),
    }
}

/// 設定 s のプロンプトが既定と違うか
pub fn is_customized(s: &Settings) -> bool {
    load_prompt_at(&prompt_path_for(s)).trim() != DEFAULT_PROMPT.trim()
}

pub fn save_prompt_at(path: &Path, text: &str) -> Result<(), String> {
    let text = text.replace("\r\n", "\n");
    if text.trim().is_empty() {
        return Err("プロンプトが空です".into());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("フォルダを作れません: {e}"))?;
    }
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, text.as_bytes())
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| format!("保存できません: {e}"))
}

/// タグ専用のプロンプトを新しく作るときの置き場所（%APPDATA%\live-caption\prompts\<タグ>.md）
pub fn tag_prompt_path(tag: &str) -> PathBuf {
    app_dir().join("prompts").join(format!("{}.md", crate::transcript::sanitize_file_name(tag)))
}

/// 議事録の書き出し先: <保存先>/<文字起こしのファイル名> 議事録.md
pub fn output_path(transcript: &Path, settings: &Settings) -> PathBuf {
    let stem = transcript.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "文字起こし".into());
    let dir = if settings.minutes_dir.trim().is_empty() {
        transcript.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        PathBuf::from(settings.minutes_dir.trim())
    };
    dir.join(format!("{stem} 議事録.md"))
}

/// 文字起こし（Markdown）の見出しから読み取った会議の情報
#[derive(Debug, Default, PartialEq)]
pub struct MeetingInfo {
    /// タグ（無ければ None）
    pub tag: Option<String>,
    pub title: String,
    pub date: String,
    pub datetime: String,
    pub speakers: String,
}

/// transcript.rs の to_markdown が書く見出し（# 行と「- 開始:」「- 終了:」「- タグ:」「- 話者:」）を読む
pub fn parse_header(md: &str) -> MeetingInfo {
    let mut info = MeetingInfo::default();
    let (mut start, mut end, mut tag) = (String::new(), String::new(), None);
    for line in md.lines().take(20) {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("- タグ:") {
            tag = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("- 開始:") {
            start = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("- 終了:") {
            end = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("- 話者:") {
            info.speakers = v.trim().to_string();
        } else if line.starts_with("**[") {
            break;
        }
    }
    info.tag = tag.filter(|t| !t.is_empty());
    info.title = info.tag.clone().unwrap_or_else(|| "（未設定）".into());
    info.date = start.split_whitespace().next().unwrap_or("").to_string();
    // 「金曜までに」のような期限をモデルが日付に直せるよう、曜日を添える
    let start = match weekday(&info.date) {
        Some(w) => start.replacen(&info.date, &format!("{}（{w}）", info.date), 1),
        None => start,
    };
    // 終了は時刻だけ（"15:04:10"）なので、開始と同じ日として「開始〜終了」にする
    info.datetime = match (start.is_empty(), end.is_empty()) {
        (false, false) => format!("{start}〜{end}"),
        (false, true) => start,
        _ => "不明".into(),
    };
    if info.speakers.is_empty() {
        info.speakers = "不明".into();
    }
    info
}

/// "2026-12-03" の曜日（"木"）
fn weekday(date: &str) -> Option<&'static str> {
    let mut it = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, d) = (it.next()??, it.next()??, it.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Sakamoto の方法（0 = 日曜）
    const T: [i64; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let w = (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d).rem_euclid(7);
    Some(["日", "月", "火", "水", "木", "金", "土"][w as usize])
}

/// 長すぎる文字起こしは中ほどを省く（先頭 2/5・末尾 3/5 を残す）
fn clip(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        return text.to_string();
    }
    let head = max * 2 / 5;
    let tail = max - head;
    let chars: Vec<char> = text.chars().collect();
    let a: String = chars[..head].iter().collect();
    let b: String = chars[n - tail..].iter().collect();
    format!("{a}\n\n> （長いため、ここで {} 文字を省略しています）\n\n{b}", n - head - tail)
}

/// プロンプトの差し込み項目を埋める。{{文字起こし}} が無ければ末尾に付け足す
pub fn fill_prompt(template: &str, info: &MeetingInfo, source: &str, terms: &[String], transcript: &str) -> String {
    let glossary = if terms.is_empty() {
        "なし".to_string()
    } else {
        terms.iter().take(MAX_TERMS).cloned().collect::<Vec<_>>().join("、")
    };
    let transcript = clip(transcript, MAX_TRANSCRIPT_CHARS);
    let mut s = template.to_string();
    for (k, v) in [
        ("{{会議名}}", info.title.as_str()),
        ("{{日付}}", info.date.as_str()),
        ("{{日時}}", info.datetime.as_str()),
        ("{{参加者}}", info.speakers.as_str()),
        ("{{文字起こし元}}", source),
        ("{{用語集}}", glossary.as_str()),
    ] {
        s = s.replace(k, v);
    }
    // 本文は最後に差し込む（本文の中に {{…}} があっても置き換えないように）
    if s.contains("{{文字起こし}}") {
        s = s.replacen("{{文字起こし}}", &transcript, 1).replace("{{文字起こし}}", "");
    } else {
        s.push_str("\n\n# 文字起こし\n<transcript>\n");
        s.push_str(&transcript);
        s.push_str("\n</transcript>\n");
    }
    s
}

/// モデルが全体を ```markdown … ``` で囲んで返したときは外す
pub fn strip_fence(s: &str) -> String {
    let t = s.trim();
    if t.starts_with("```") && t.ends_with("```") && t.len() > 6 {
        let inner = &t[3..t.len() - 3];
        // 開きの行（```markdown など）を落とす
        let inner = match inner.find('\n') {
            Some(i) => &inner[i + 1..],
            None => inner,
        };
        return inner.trim().to_string() + "\n";
    }
    t.to_string() + "\n"
}

/// 文字起こしのファイルから議事録を作って書き出す（ブロックする。別スレッドから呼ぶ）。書き出したパスを返す
pub fn generate(transcript_path: &Path) -> Result<PathBuf, String> {
    let key = openrouter::load_key().ok_or("OpenRouter の APIキーが未設定です（設定 →「トピック要約」で入れる）")?;
    let md = std::fs::read_to_string(transcript_path).map_err(|e| format!("文字起こしを読めません: {e}"))?;
    let info = parse_header(&md);
    let settings = config::load().for_tag(info.tag.as_deref());
    let terms = config::load_dictionary_for(&settings).terms;
    let source = transcript_path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let prompt = fill_prompt(&load_prompt_at(&prompt_path_for(&settings)), &info, &source, &terms, &md);
    // 長い会議でも議事録が途切れないよう、出力の上限は大きめにとる
    let out = openrouter::chat(&key, &settings.minutes_model, SYSTEM_PROMPT, &prompt, 16_000, 600, "議事録")?;
    let path = output_path(transcript_path, &settings);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("保存先のフォルダを作れません: {e}"))?;
    }
    std::fs::write(&path, strip_fence(&out).as_bytes()).map_err(|e| format!("議事録を保存できません: {e}"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MD: &str = "# 定例MTG 2026-11-26 17:00\n\n- タグ: 定例MTG\n- 開始: 2026-11-26 17:00:05\n- 終了: 17:42:10\n- モデル: Soniox stt-rt-v6\n- 話者: 山田, 話者2\n\n**[00:10] 山田**\n\nこんにちは {{会議名}}\n\n";

    #[test]
    fn reads_header() {
        let i = parse_header(MD);
        assert_eq!(i.title, "定例MTG");
        assert_eq!(i.tag.as_deref(), Some("定例MTG"));
        assert_eq!(i.date, "2026-11-26");
        assert_eq!(i.datetime, "2026-11-26（木） 17:00:05〜17:42:10");
        assert_eq!(weekday("2026-12-03"), Some("木"));
        assert_eq!(weekday("2024-02-29"), Some("木"));
        assert_eq!(weekday("x"), None);
        assert_eq!(i.speakers, "山田, 話者2");
        let i = parse_header("# ライブ文字起こし: 2026-11-26 17:00\n\n- 開始: 2026-11-26 17:00:05\n- 終了: （記録中）\n");
        assert_eq!(i.title, "（未設定）");
        assert_eq!(i.speakers, "不明");
    }

    #[test]
    fn fills_placeholders_but_not_inside_transcript() {
        let i = parse_header(MD);
        let p = fill_prompt(DEFAULT_PROMPT, &i, "定例MTG 2026-11-26 1700.md", &["Claude".into(), "サンプル商事".into()], MD);
        assert!(p.contains("- 会議名: 定例MTG"));
        assert!(p.contains("# 定例MTG 議事録 2026-11-26"));
        assert!(p.contains("用語集（固有名詞・専門用語）: Claude、サンプル商事"));
        // 文字起こしの本文中の {{会議名}} は置き換えない
        assert!(p.contains("こんにちは {{会議名}}"));
        assert!(!p.contains("{{文字起こし}}"));
        let p = fill_prompt("要約して", &i, "x.md", &[], "本文");
        assert!(p.starts_with("要約して") && p.contains("<transcript>\n本文\n</transcript>"));
    }

    #[test]
    fn clips_long_transcript() {
        let long = "あ".repeat(100) + &"い".repeat(100);
        let c = clip(&long, 50);
        assert!(c.starts_with(&"あ".repeat(20)) && c.ends_with(&"い".repeat(30)) && c.contains("150 文字を省略"));
        assert_eq!(clip("短い", 50), "短い");
    }

    #[test]
    fn strips_whole_fence_only() {
        assert_eq!(strip_fence("```markdown\n# 議事録\n- a\n```"), "# 議事録\n- a\n");
        assert_eq!(strip_fence("# 議事録\n```\ncode\n```\n後"), "# 議事録\n```\ncode\n```\n後\n");
    }

    #[test]
    fn output_next_to_transcript_by_default() {
        let t = Path::new(r"C:\x\定例MTG 2026-11-26 1700.md");
        let s = Settings::default();
        assert_eq!(output_path(t, &s), PathBuf::from(r"C:\x\定例MTG 2026-11-26 1700 議事録.md"));
        let s = Settings { minutes_dir: r"D:\minutes".into(), ..Settings::default() };
        assert_eq!(output_path(t, &s), PathBuf::from(r"D:\minutes\定例MTG 2026-11-26 1700 議事録.md"));
    }
}
