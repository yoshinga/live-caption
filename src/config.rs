//! 設定（%APPDATA%\live-caption\settings.json）と、辞書（dictionary.json）の読み込み。

use serde::{Deserialize, Serialize};

use crate::util::{app_dir, documents_dir, log};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub model: String,
    pub language_hints: Vec<String>,
    /// 書き出し先フォルダ。空ならドキュメント\Live Caption
    pub output_dir: String,
    /// 辞書ファイル（dictionary.json）。空なら %APPDATA%\live-caption\dictionary.json
    pub dictionary_path: String,
    /// 空なら既定の録音デバイス（イヤホンのマイク）
    pub mic_device_id: String,
    /// 共有辞書の用語を context.terms として送り、置き換え辞書を書き出しに適用する
    pub use_dictionary: bool,
    /// 字幕の文字サイズ（96dpi 換算 px）
    pub font_size: i32,
    /// ウィンドウの不透明度 (60..=255)
    pub opacity: u8,
    /// 前回のウィンドウ位置 [x, y, w, h]（空なら画面下中央）
    pub window: Vec<i32>,
    /// 記録に付けるタグ（表示は名前順）
    pub tags: Vec<String>,
    /// 話者に付けたことのある名前（話者の名前を選ぶ小窓の候補。表示は名前順）
    pub speaker_names: Vec<String>,
    /// 字幕を画面共有・録画に映さない（既定はオン）
    pub hide_from_capture: bool,
    /// 記録中に「いまのトピック」を定期的に要約する（OpenRouter。キーは openrouter.bin に暗号化して保存）
    pub summary_enabled: bool,
    /// 要約に使う OpenRouter のモデル
    pub summary_model: String,
    /// 要約の間隔（分）
    pub summary_interval_min: u32,
    /// 記録を止めて保存したあと、議事録を自動で作る（OpenRouter。キーはトピック要約と共通）
    pub minutes_enabled: bool,
    /// 議事録に使う OpenRouter のモデル
    pub minutes_model: String,
    /// 議事録の保存先フォルダ。空なら文字起こしと同じフォルダ
    pub minutes_dir: String,
    /// 議事録のプロンプトのファイル。空なら %APPDATA%\live-caption\minutes_prompt.md（無ければ既定のプロンプト）
    pub minutes_prompt_path: String,
    /// タグごとの設定（書いた項目だけ上書きする。書いていない項目は上の既定の設定を使う）
    pub tag_profiles: Vec<TagProfile>,
    /// 相槌だけの発言（「はい。」「うん、うん。」など）を字幕と書き出しから消す
    pub filler_removal: bool,
    /// 消す相槌（完全一致。句読点で区切った全部がこの中のどれかなら相槌だけの発言とみなす）
    pub fillers: Vec<String>,
}

/// 消す相槌の既定（2026-12-03 の会議の書き起こしで、相槌だけの発言に多かったもの）
pub const DEFAULT_FILLERS: &[&str] = &[
    "はい", "はいはい", "うん", "うんうん", "ええ", "ええええ", "ああ", "あー", "えー", "うーん", "うーむ", "ふーん", "へえ", "へー", "ほう", "おお",
    "そうですね", "そうですよね", "そうですか", "なるほど", "なるほどね",
];

/// タグごとの設定。None の項目は既定の設定を使う
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TagProfile {
    pub tag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dictionary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_dictionary: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language_hints: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes_prompt_path: Option<String>,
}

impl TagProfile {
    /// 上書きする項目が 1 つも無いか
    pub fn is_empty(&self) -> bool {
        *self == TagProfile { tag: self.tag.clone(), ..Default::default() }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            model: "stt-rt-v6".into(),
            language_hints: vec!["ja".into(), "en".into()],
            output_dir: String::new(),
            dictionary_path: String::new(),
            mic_device_id: String::new(),
            use_dictionary: true,
            font_size: 16,
            opacity: 225,
            window: Vec::new(),
            tags: Vec::new(),
            speaker_names: Vec::new(),
            hide_from_capture: true,
            // 書き起こしを外部の LLM に送るので、既定はオフ（設定画面でオンにする）
            summary_enabled: false,
            summary_model: "deepseek/deepseek-v4.1-flash".into(),
            summary_interval_min: 5,
            // トピック要約と同じく、書き起こしを外部の LLM に送るので既定はオフ
            minutes_enabled: false,
            minutes_model: "deepseek/deepseek-v4.1-flash".into(),
            minutes_dir: String::new(),
            minutes_prompt_path: String::new(),
            tag_profiles: Vec::new(),
            filler_removal: true,
            fillers: DEFAULT_FILLERS.iter().map(|s| s.to_string()).collect(),
        }
    }
}

fn path() -> std::path::PathBuf {
    app_dir().join("settings.json")
}

pub fn load() -> Settings {
    match std::fs::read_to_string(path()) {
        Ok(s) => serde_json::from_str(s.trim_start_matches('\u{feff}')).unwrap_or_else(|e| {
            log(&format!("settings.json の解析に失敗、既定値を使用: {e}"));
            Settings::default()
        }),
        Err(_) => {
            let s = Settings::default();
            save(&s);
            s
        }
    }
}

pub fn save(s: &Settings) {
    let json = serde_json::to_string_pretty(s).unwrap_or_default();
    let tmp = app_dir().join("settings.json.tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, path());
    }
}

/// いま記録しているタグ（ui.rs が記録の開始・タグの変更・停止のたびに入れる）。
/// 辞書の読み込みと追加（dict_file.rs）は、このタグの設定に従う
static ACTIVE_TAG: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_active_tag(tag: Option<String>) {
    *ACTIVE_TAG.lock().unwrap() = tag;
}

pub fn active_tag() -> Option<String> {
    ACTIVE_TAG.lock().unwrap().clone()
}

/// いま記録しているタグの設定を重ねた設定
pub fn load_effective() -> Settings {
    load().for_tag(active_tag().as_deref())
}

impl Settings {
    /// tag の設定を重ねた設定を返す（タグの設定が無い項目は既定のまま）
    pub fn for_tag(&self, tag: Option<&str>) -> Settings {
        let mut s = self.clone();
        let Some(p) = tag.and_then(|t| self.profile(t)) else { return s };
        let p = p.clone();
        if let Some(v) = p.output_dir.filter(|v| !v.trim().is_empty()) {
            s.output_dir = v;
        }
        if let Some(v) = p.dictionary_path.filter(|v| !v.trim().is_empty()) {
            s.dictionary_path = v;
        }
        if let Some(v) = p.use_dictionary {
            s.use_dictionary = v;
        }
        if let Some(v) = p.language_hints.filter(|v| !v.is_empty()) {
            s.language_hints = v;
        }
        if let Some(v) = p.summary_enabled {
            s.summary_enabled = v;
        }
        if let Some(v) = p.minutes_enabled {
            s.minutes_enabled = v;
        }
        if let Some(v) = p.minutes_model.filter(|v| !v.trim().is_empty()) {
            s.minutes_model = v;
        }
        if let Some(v) = p.minutes_dir.filter(|v| !v.trim().is_empty()) {
            s.minutes_dir = v;
        }
        if let Some(v) = p.minutes_prompt_path.filter(|v| !v.trim().is_empty()) {
            s.minutes_prompt_path = v;
        }
        s
    }

    pub fn profile(&self, tag: &str) -> Option<&TagProfile> {
        self.tag_profiles.iter().find(|p| p.tag == tag)
    }

    /// tag の設定を書き換える（無ければ作る。上書きが 1 つも無くなったら消す）
    pub fn edit_profile(&mut self, tag: &str, f: impl FnOnce(&mut TagProfile)) {
        let i = match self.tag_profiles.iter().position(|p| p.tag == tag) {
            Some(i) => i,
            None => {
                self.tag_profiles.push(TagProfile { tag: tag.to_string(), ..Default::default() });
                self.tag_profiles.len() - 1
            }
        };
        f(&mut self.tag_profiles[i]);
        if self.tag_profiles[i].is_empty() {
            self.tag_profiles.remove(i);
        }
    }

    pub fn output_dir(&self) -> std::path::PathBuf {
        if !self.output_dir.trim().is_empty() {
            return self.output_dir.trim().into();
        }
        match documents_dir() {
            Some(d) => d.join("Live Caption"),
            None => app_dir().join("transcripts"),
        }
    }

    pub fn dictionary_path(&self) -> std::path::PathBuf {
        if !self.dictionary_path.trim().is_empty() {
            return self.dictionary_path.trim().into();
        }
        app_dir().join("dictionary.json")
    }
}

// ---- 辞書（Settings::dictionary_path）。ここでは読むだけで、追加は dict_file.rs ----

#[derive(Deserialize)]
#[serde(untagged)]
enum RawTerm {
    Plain(String),
    Full {
        term: String,
        #[serde(default)]
        disabled: bool,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawReplacement {
    /// 旧形式 [誤, 正]
    Pair(String, String),
    Full {
        from: OneOrMany,
        to: String,
        #[serde(default)]
        disabled: bool,
    },
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawDictionary {
    terms: Vec<RawTerm>,
    replacements: Vec<RawReplacement>,
}

#[derive(Default, Clone)]
pub struct Dictionary {
    pub terms: Vec<String>,
    /// (誤, 正)。長い「誤」から順に並べてある
    pub replacements: Vec<(String, String)>,
}

impl Dictionary {
    pub fn apply(&self, text: &str) -> String {
        let mut s = text.to_string();
        for (from, to) in &self.replacements {
            if !from.is_empty() && s.contains(from.as_str()) {
                s = s.replace(from.as_str(), to);
            }
        }
        s
    }
}

/// いま記録しているタグの辞書を読む
pub fn load_dictionary() -> Dictionary {
    load_dictionary_for(&load_effective())
}

/// 設定 s の辞書を読む（use_dictionary がオフなら空）
pub fn load_dictionary_for(s: &Settings) -> Dictionary {
    if !s.use_dictionary {
        return Dictionary::default();
    }
    let Ok(text) = std::fs::read_to_string(s.dictionary_path()) else { return Dictionary::default() };
    parse_dictionary(&text)
}

fn parse_dictionary(text: &str) -> Dictionary {
    let raw: RawDictionary = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(d) => d,
        Err(e) => {
            log(&format!("辞書の解析に失敗: {e}"));
            return Dictionary::default();
        }
    };
    let terms = raw
        .terms
        .into_iter()
        .filter_map(|t| match t {
            RawTerm::Plain(s) => Some(s),
            RawTerm::Full { term, disabled: false } => Some(term),
            _ => None,
        })
        .collect();
    let mut replacements = Vec::new();
    for r in raw.replacements {
        match r {
            RawReplacement::Pair(f, t) => replacements.push((f, t)),
            RawReplacement::Full { from, to, disabled: false } => match from {
                OneOrMany::One(f) => replacements.push((f, to)),
                OneOrMany::Many(fs) => replacements.extend(fs.into_iter().map(|f| (f, to.clone()))),
            },
            _ => {}
        }
    }
    replacements.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
    Dictionary { terms, replacements }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_profile_overrides_only_set_fields() {
        let mut s = Settings { output_dir: r"C:\base".into(), ..Settings::default() };
        s.edit_profile("案件A", |p| {
            p.output_dir = Some(r"C:\a".into());
            p.minutes_enabled = Some(true);
            p.dictionary_path = Some("  ".into());
        });
        let e = s.for_tag(Some("案件A"));
        assert_eq!(e.output_dir, r"C:\a");
        assert!(e.minutes_enabled);
        // 空白だけの上書きは既定のまま
        assert_eq!(e.dictionary_path, "");
        assert_eq!(e.summary_model, s.summary_model);
        // 設定の無いタグ・タグなしは既定
        assert_eq!(s.for_tag(Some("ほか")).output_dir, r"C:\base");
        assert_eq!(s.for_tag(None).output_dir, r"C:\base");
        // 上書きを全部外したら設定ごと消える
        s.edit_profile("案件A", |p| *p = TagProfile { tag: p.tag.clone(), ..Default::default() });
        assert!(s.tag_profiles.is_empty());
        // 書いていない項目は JSON に出さない
        s.edit_profile("B", |p| p.summary_enabled = Some(false));
        let j = serde_json::to_string(&s.tag_profiles).unwrap();
        assert_eq!(j, r#"[{"tag":"B","summary_enabled":false}]"#);
    }

    #[test]
    fn parses_shared_dictionary() {
        let d = parse_dictionary(
            r#"{"terms":["Claude",{"term":"サンプル商事","category":"会社"},{"term":"Grok","disabled":true}],
                "fillers":["えー"],
                "replacements":[["看板","kanban"],{"from":["サンプル正時","三振る商事"],"to":"サンプル商事"},{"from":"あ","to":"い","disabled":true}]}"#,
        );
        assert_eq!(d.terms, vec!["Claude", "サンプル商事"]);
        assert_eq!(d.apply("サンプル正時さんの看板"), "サンプル商事さんのkanban");
        assert_eq!(d.apply("あ"), "あ");
    }
}

/// タグを使った（または追加した）。無ければ一覧に足して保存する（表示は名前順）
pub fn touch_tag(tag: &str) {
    let mut s = load();
    if !s.tags.iter().any(|t| t == tag) {
        s.tags.push(tag.to_string());
        save(&s);
    }
}

/// タグを一覧から消す（既存の文字起こしファイルには影響しない）
pub fn remove_tag(tag: &str) {
    let mut s = load();
    s.tags.retain(|t| t != tag);
    save(&s);
}

/// 話者の名前を使った。無ければ候補に足して保存する
pub fn touch_speaker_name(name: &str) {
    let mut s = load();
    if !s.speaker_names.iter().any(|t| t == name) {
        s.speaker_names.push(name.to_string());
        save(&s);
    }
}

/// 話者の名前を候補から消す（既存の文字起こしファイルには影響しない）
pub fn remove_speaker_name(name: &str) {
    let mut s = load();
    s.speaker_names.retain(|t| t != name);
    save(&s);
}
