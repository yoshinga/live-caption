//! 確定したトークンを話者ごとの発言にまとめ、Markdown に書き出す。
//! 画面表示用の段落（話者ごと）もここから作る。

use std::collections::HashMap;
use std::path::PathBuf;

use crate::config::Dictionary;
use crate::soniox::Token;
use crate::util::{fmt_offset, log, now_local, strip_cjk_spaces};

/// 同じ話者でもこれ以上間が空いたら別の発言として区切る
const PAUSE_SPLIT_MS: u64 = 8_000;

#[derive(Clone, Debug)]
pub struct Segment {
    pub speaker: Option<String>,
    /// 何回目の接続か（話者番号は接続ごとに振り直される）
    pub session: u32,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    /// 表示用に整えた text のキャッシュ（text が伸びたら捨てる）
    cleaned: Option<String>,
}

/// 画面表示の 1 段落（話者が変わるごとに 1 つ）
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayPara {
    /// None なら話者不明。note が true のときは再接続などのお知らせ
    pub speaker: Option<String>,
    /// 何回目の接続の話者か（名前は接続ごとの話者番号に付く）
    pub session: u32,
    /// 行頭に出す名前（名前が付いていればその名前、無ければ「話者N」）
    pub label: String,
    pub note: bool,
    /// 確定済みのテキスト
    pub text: String,
    /// 確定前のテキスト（薄く表示）
    pub pending: String,
    /// 行頭の名前の色（0 は薄い灰色、1〜 は話者ごとの色）
    pub color: usize,
    /// 行頭の名前をクリックして名前を付けられるか（話者番号が付いているとき）
    pub clickable: bool,
}

#[derive(Clone, Debug)]
pub enum Entry {
    Seg(Segment),
    Note(String),
}

pub struct Transcript {
    pub path: PathBuf,
    pub model: String,
    started_at: String,
    title_stamp: String,
    /// ファイル名用の日付 "2026-11-26" と時刻 "1643"（記録開始時点）
    date: String,
    hm: String,
    /// 何の記録か（例: サンプル商事MTG）。None なら未設定
    pub tag: Option<String>,
    finished_at: Option<String>,
    entries: Vec<Entry>,
    nonfinal: Vec<Token>,
    session: u32,
    /// 話者に付けた名前。キーは (接続の回数, 話者番号)
    names: HashMap<(u32, String), String>,
    dict: Dictionary,
    /// 相槌だけの発言として消すもの（空なら消さない）
    fillers: Vec<String>,
    pub dirty: bool,
}

/// 句読点・空白で区切ったときの区切り文字
fn is_filler_sep(c: char) -> bool {
    c.is_whitespace() || "。、，．,.!?！？…・「」『』（）()".contains(c)
}

/// text が相槌だけか（句読点で区切った全部が fillers のどれかと完全一致する）
pub fn is_filler(fillers: &[String], text: &str) -> bool {
    if fillers.is_empty() {
        return false;
    }
    let mut parts = text.split(is_filler_sep).filter(|p| !p.is_empty()).peekable();
    parts.peek().is_some() && parts.all(|p| fillers.iter().any(|f| f == p))
}

/// 1 つの発言を字幕・書き出しでどう見せるか
struct View {
    /// 同じ値が続く発言は 1 段落にまとめる
    key: (u32, String),
    label: String,
    color: usize,
    clickable: bool,
}

fn view_of(names: &HashMap<(u32, String), String>, s: &Segment) -> View {
    View {
        key: (s.session, s.speaker.clone().unwrap_or_else(|| "?".into())),
        label: label_of(names, s.session, &s.speaker),
        color: speaker_num(&s.speaker),
        clickable: s.speaker.is_some(),
    }
}

fn speaker_num(s: &Option<String>) -> usize {
    s.as_deref().and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// 書き出し先のファイル名を決める（同じ分に 2 回始めたら -2, -3…）
pub fn new_path(dir: &std::path::Path) -> PathBuf {
    let stamp = now_local().file_stamp();
    let mut p = dir.join(format!("caption-{stamp}.md"));
    let mut i = 2;
    while p.exists() {
        p = dir.join(format!("caption-{stamp}-{i}.md"));
        i += 1;
    }
    p
}

fn speaker_label(s: &Option<String>) -> String {
    match s {
        Some(n) => format!("話者{n}"),
        None => "話者?".into(),
    }
}

fn label_of(names: &HashMap<(u32, String), String>, session: u32, s: &Option<String>) -> String {
    s.as_ref()
        .and_then(|n| names.get(&(session, n.clone())))
        .cloned()
        .unwrap_or_else(|| speaker_label(s))
}

impl Transcript {
    pub fn new(path: PathBuf, model: String, dict: Dictionary) -> Self {
        let now = now_local();
        Transcript {
            path,
            model,
            started_at: now.datetime(),
            title_stamp: format!("{:04}-{:02}-{:02} {:02}:{:02}", now.y, now.mo, now.d, now.h, now.mi),
            date: format!("{:04}-{:02}-{:02}", now.y, now.mo, now.d),
            hm: format!("{:02}{:02}", now.h, now.mi),
            tag: None,
            finished_at: None,
            entries: Vec::new(),
            nonfinal: Vec::new(),
            session: 1,
            names: HashMap::new(),
            dict,
            fillers: Vec::new(),
            dirty: true,
        }
    }

    pub fn add_finals(&mut self, tokens: &[Token]) {
        for tok in tokens {
            let last_speaker = self.entries.iter().rev().find_map(|e| match e {
                Entry::Seg(s) => Some(s.speaker.clone()),
                Entry::Note(_) => None,
            });
            // 話者が付いていないトークン（句読点など）は直前の話者に寄せる
            let speaker = tok.speaker.clone().or_else(|| last_speaker.flatten());
            let session = self.session;
            match self.entries.last_mut() {
                Some(Entry::Seg(seg))
                    if seg.speaker == speaker
                        && seg.session == session
                        && tok.start_ms.saturating_sub(seg.end_ms) < PAUSE_SPLIT_MS =>
                {
                    seg.text.push_str(&tok.text);
                    seg.cleaned = None;
                    seg.end_ms = seg.end_ms.max(tok.end_ms);
                }
                _ => {
                    // 話者の切れ目の先頭スペースは落とす
                    let text = tok.text.trim_start().to_string();
                    if text.is_empty() {
                        continue;
                    }
                    self.entries.push(Entry::Seg(Segment {
                        speaker,
                        session,
                        start_ms: tok.start_ms,
                        end_ms: tok.end_ms,
                        text,
                        cleaned: None,
                    }));
                }
            }
            self.dirty = true;
        }
    }

    pub fn set_nonfinal(&mut self, tokens: Vec<Token>) {
        self.nonfinal = tokens;
    }

    /// 再接続した。以降の話者番号は振り直しになる
    pub fn mark_reconnect(&mut self, reason: &str) {
        self.session += 1;
        self.nonfinal.clear();
        self.entries.push(Entry::Note(format!(
            "{} 接続し直しました（{reason}）。ここから話者番号が振り直されています",
            now_local().time()
        )));
        self.dirty = true;
    }

    pub fn note(&mut self, text: &str) {
        self.entries.push(Entry::Note(format!("{} {text}", now_local().time())));
        self.dirty = true;
    }

    pub fn finish(&mut self) {
        self.nonfinal.clear();
        self.finished_at = Some(now_local().time());
        self.dirty = true;
    }

    /// 保存先のフォルダを変える（タグごとの保存先）。既に書き出したファイルも移す
    pub fn move_to_dir(&mut self, dir: &std::path::Path) {
        if self.path.parent() == Some(dir) {
            return;
        }
        if let Err(e) = std::fs::create_dir_all(dir) {
            log(&format!("保存先のフォルダを作れません: {e}"));
            return;
        }
        let name = self.path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
        let mut p = dir.join(&name);
        let stem = self.path.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let mut i = 2;
        while p.exists() {
            p = dir.join(format!("{stem}-{i}.md"));
            i += 1;
        }
        if self.path.exists() {
            // 別のドライブへは rename できないので、写してから消す
            let moved = std::fs::rename(&self.path, &p).or_else(|_| std::fs::copy(&self.path, &p).and_then(|_| std::fs::remove_file(&self.path)));
            if let Err(e) = moved {
                log(&format!("文字起こしを移せません: {e}"));
                return;
            }
        }
        self.path = p;
        self.dirty = true;
    }

    /// タグを付ける（変える）。ファイル名を「タグ 日付 時刻.md」に変え、既に書き出したファイルも改名する
    pub fn set_tag(&mut self, tag: Option<String>) {
        let tag = tag.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        let dir = self.path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let stem = match &tag {
            Some(t) => format!("{} {} {}", sanitize_file_name(t), self.date, self.hm),
            None => format!("caption-{}-{}", self.date, self.hm),
        };
        let mut p = dir.join(format!("{stem}.md"));
        let mut i = 2;
        while p.exists() && p != self.path {
            p = dir.join(format!("{stem}-{i}.md"));
            i += 1;
        }
        if p != self.path {
            if self.path.exists() {
                if let Err(e) = std::fs::rename(&self.path, &p) {
                    log(&format!("ファイル名を変えられません: {e}"));
                    return;
                }
            }
            self.path = p;
        }
        self.tag = tag;
        self.dirty = true;
        self.save();
    }

    /// 話者に名前を付ける（None で外して「話者N」に戻す）。字幕にも書き出しにも、さかのぼって反映される
    pub fn set_speaker_name(&mut self, session: u32, speaker: &str, name: Option<String>) {
        let key = (session, speaker.to_string());
        match name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()) {
            Some(n) => {
                self.names.insert(key, n);
            }
            None => {
                self.names.remove(&key);
            }
        }
        self.dirty = true;
        self.save();
    }

    pub fn speaker_name(&self, session: u32, speaker: &str) -> Option<String> {
        self.names.get(&(session, speaker.to_string())).cloned()
    }

    /// 今の接続で出てきた話者番号（出てきた順）
    pub fn current_speakers(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        let seen = self.entries.iter().filter_map(|e| match e {
            Entry::Seg(s) if s.session == self.session => s.speaker.clone(),
            _ => None,
        });
        for sp in seen.chain(self.nonfinal.iter().filter_map(|t| t.speaker.clone())) {
            if !v.contains(&sp) {
                v.push(sp);
            }
        }
        v
    }

    /// 要約に渡す直近の書き起こし。最後の発言から window_ms さかのぼった範囲を「[mm:ss] 話者: 本文」で並べ、
    /// max_chars を超えたら古いほうから削る
    pub fn recent_text(&self, window_ms: u64, max_chars: usize) -> String {
        let last_end = self.entries.iter().rev().find_map(|e| match e {
            Entry::Seg(s) => Some(s.end_ms),
            _ => None,
        });
        let Some(last_end) = last_end else { return String::new() };
        let from = last_end.saturating_sub(window_ms);
        let mut lines: Vec<String> = Vec::new();
        for e in &self.entries {
            if let Entry::Seg(s) = e {
                if s.end_ms < from {
                    continue;
                }
                let text = self.clean(&s.text);
                if !text.is_empty() && !is_filler(&self.fillers, &text) {
                    lines.push(format!("[{}] {}: {}", fmt_offset(s.start_ms), self.view(s).label, text));
                }
            }
        }
        let mut total: usize = lines.iter().map(|l| l.chars().count() + 1).sum();
        let mut skip = 0;
        while total > max_chars && skip + 1 < lines.len() {
            total -= lines[skip].chars().count() + 1;
            skip += 1;
        }
        let mut out = lines[skip..].join("
");
        if out.chars().count() > max_chars {
            // 1 発言だけで長すぎるときは末尾を残す
            let n = out.chars().count();
            out = out.chars().skip(n - max_chars).collect();
        }
        out
    }

    /// 確定した文字数の合計（前回の要約から発言が増えたかの判定に使う）
    pub fn final_chars(&self) -> usize {
        self.entries.iter().map(|e| if let Entry::Seg(s) = e { s.text.len() } else { 0 }).sum()
    }

    fn view(&self, s: &Segment) -> View {
        view_of(&self.names, s)
    }

    /// 相槌だけの発言として消すもの（空で消さない）。これまでの発言にもさかのぼって効く
    pub fn set_fillers(&mut self, fillers: Vec<String>) {
        let mut v: Vec<String> = Vec::new();
        for f in fillers {
            let f = f.trim().to_string();
            if !f.is_empty() && !v.contains(&f) {
                v.push(f);
            }
        }
        if v != self.fillers {
            self.fillers = v;
            self.dirty = true;
        }
    }

    pub fn current_session(&self) -> u32 {
        self.session
    }

    /// 置き換え辞書を差し替える（記録中に辞書へ追加したとき）。これまでの発言にもさかのぼって効く
    pub fn set_dictionary(&mut self, dict: Dictionary) {
        self.dict = dict;
        for e in self.entries.iter_mut() {
            if let Entry::Seg(s) = e {
                s.cleaned = None;
            }
        }
        self.dirty = true;
        self.save();
    }

    /// 字幕に出ている文字（辞書適用後）の中に word が何回出てくるか
    pub fn count_in_display(&self, word: &str) -> usize {
        if word.is_empty() {
            return 0;
        }
        self.entries
            .iter()
            .map(|e| match e {
                Entry::Seg(s) => match &s.cleaned {
                    Some(c) => c.matches(word).count(),
                    None => self.clean(&s.text).matches(word).count(),
                },
                _ => 0,
            })
            .sum::<usize>()
            + self.clean(&self.nonfinal.iter().map(|t| t.text.as_str()).collect::<String>()).matches(word).count()
    }

    pub fn is_empty(&self) -> bool {
        !self.entries.iter().any(|e| matches!(e, Entry::Seg(_)))
    }

    fn clean(&self, raw: &str) -> String {
        self.dict.apply(&strip_cjk_spaces(raw))
    }

    pub fn to_markdown(&self) -> String {
        let mut speakers: Vec<String> = Vec::new();
        for e in &self.entries {
            if let Entry::Seg(s) = e {
                let v = self.view(s);
                let text = self.clean(&s.text);
                if text.is_empty() || is_filler(&self.fillers, &text) {
                    continue;
                }
                if !speakers.contains(&v.label) {
                    speakers.push(v.label);
                }
            }
        }
        let mut md = String::new();
        match &self.tag {
            Some(t) => {
                md.push_str(&format!("# {t} {}\n\n", self.title_stamp));
                md.push_str(&format!("- タグ: {t}\n"));
            }
            None => md.push_str(&format!("# ライブ文字起こし: {}\n\n", self.title_stamp)),
        }
        md.push_str(&format!("- 開始: {}\n", self.started_at));
        md.push_str(&format!("- 終了: {}\n", self.finished_at.as_deref().unwrap_or("（記録中）")));
        md.push_str(&format!("- モデル: Soniox {}（リアルタイム / 話者分離）\n", self.model));
        md.push_str("- 音声: マイク＋PCの再生音をミックス\n");
        if !speakers.is_empty() {
            md.push_str(&format!("- 話者: {}\n", speakers.join(", ")));
        }
        md.push('\n');
        for e in &self.entries {
            match e {
                Entry::Seg(s) => {
                    let text = self.clean(&s.text);
                    if text.is_empty() || is_filler(&self.fillers, &text) {
                        continue;
                    }
                    let label = self.view(s).label;
                    md.push_str(&format!("**[{}] {}**\n\n{}\n\n", fmt_offset(s.start_ms), label, text));
                }
                Entry::Note(n) => md.push_str(&format!("> {n}\n\n")),
            }
        }
        md
    }

    pub fn save(&mut self) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("md.tmp");
        let res = std::fs::write(&tmp, self.to_markdown().as_bytes()).and_then(|_| std::fs::rename(&tmp, &self.path));
        match res {
            Ok(()) => self.dirty = false,
            Err(e) => log(&format!("書き出しに失敗: {e}")),
        }
    }

    /// 画面表示用の段落。話者が変わるごとに段落を分ける（同じ話者が続く間は 1 段落にまとめる）。
    /// 確定前のトークンも話者ごとに分け、直前と同じ話者なら最後の段落の続きとして薄く出す
    pub fn display_paras(&mut self) -> Vec<DisplayPara> {
        let dict = &self.dict;
        let names = &self.names;
        let fillers = &self.fillers;
        let mut paras: Vec<DisplayPara> = Vec::new();
        // 段落ごとのまとめるキー（paras と同じ並び）
        let mut keys: Vec<Option<(u32, String)>> = Vec::new();
        let mut last_session = 0;
        // 最後の発言（書き起こし中）の話者
        let mut open: Option<Option<String>> = None;
        for e in self.entries.iter_mut() {
            match e {
                Entry::Seg(s) => {
                    let cleaned = s.cleaned.get_or_insert_with(|| dict.apply(&strip_cjk_spaces(&s.text))).clone();
                    open = None;
                    if cleaned.is_empty() || is_filler(fillers, &cleaned) {
                        continue;
                    }
                    let v = view_of(names, s);
                    match (paras.last_mut(), keys.last()) {
                        (Some(p), Some(Some(k))) if !p.note && *k == v.key => p.text.push_str(&cleaned),
                        _ => {
                            paras.push(DisplayPara {
                                speaker: s.speaker.clone(),
                                session: s.session,
                                label: v.label,
                                note: false,
                                text: cleaned,
                                pending: String::new(),
                                color: v.color,
                                clickable: v.clickable,
                            });
                            keys.push(Some(v.key));
                        }
                    }
                    open = Some(s.speaker.clone());
                    last_session = s.session;
                }
                Entry::Note(n) => {
                    open = None;
                    paras.push(DisplayPara {
                        speaker: None,
                        session: last_session,
                        label: String::new(),
                        note: true,
                        text: n.clone(),
                        pending: String::new(),
                        color: 0,
                        clickable: false,
                    });
                    keys.push(None);
                }
            }
        }

        // 確定前のトークンを話者ごとのまとまりに分ける
        let mut groups: Vec<(Option<String>, String)> = Vec::new();
        let mut cur: Option<String> = match &open {
            Some(sp) => sp.clone(),
            None => paras.last().filter(|p| !p.note).and_then(|p| p.speaker.clone()),
        };
        for t in &self.nonfinal {
            if t.speaker.is_some() {
                cur = t.speaker.clone();
            }
            match groups.last_mut() {
                Some((sp, text)) if *sp == cur => text.push_str(&t.text),
                _ => groups.push((cur.clone(), t.text.clone())),
            }
        }
        let session = self.session;
        for (i, (sp, raw)) in groups.into_iter().enumerate() {
            // 確定前の文字にも置き換え辞書を当てる（途中で切れている語は、確定したときに置き換わる）
            let text = dict.apply(&strip_cjk_spaces(&raw));
            if text.is_empty() {
                continue;
            }
            // 書き起こし中の発言の続きなら、その段落に薄く足す
            let cont = paras.len().checked_sub(1).filter(|&j| i == 0 && !paras[j].note && paras[j].speaker == sp && paras[j].session == session);
            match cont {
                Some(j) => paras[j].pending = text,
                None => {
                    let (label, color, clickable) = (label_of(names, session, &sp), speaker_num(&sp), sp.is_some());
                    paras.push(DisplayPara { speaker: sp, session, label, note: false, text: String::new(), pending: text, color, clickable })
                }
            }
        }
        paras
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(text: &str, sp: &str, start: u64) -> Token {
        Token { text: text.into(), speaker: Some(sp.into()), start_ms: start, end_ms: start + 300 }
    }

    #[test]
    fn groups_by_speaker_and_writes_markdown() {
        let mut t = Transcript::new(PathBuf::from("x.md"), "stt-rt-v6".into(), Dictionary::default());
        t.add_finals(&[tok("お疲れ", "1", 0), tok("様です", "1", 300), tok(" 。", "1", 600)]);
        t.add_finals(&[tok(" はい", "2", 2000), tok(" 。", "2", 2300)]);
        t.add_finals(&[tok("では", "1", 4000)]);
        let md = t.to_markdown();
        assert!(md.contains("**[00:00] 話者1**\n\nお疲れ様です。\n\n"), "{md}");
        assert!(md.contains("**[00:02] 話者2**\n\nはい。\n\n"), "{md}");
        assert!(md.contains("**[00:04] 話者1**\n\nでは\n\n"), "{md}");
        assert!(md.contains("- 話者: 話者1, 話者2"));
    }

    #[test]
    fn splits_on_long_pause_and_reconnect() {
        let mut t = Transcript::new(PathBuf::from("x.md"), "m".into(), Dictionary::default());
        t.add_finals(&[tok("a", "1", 0), tok("b", "1", 20_000)]);
        t.mark_reconnect("テスト");
        t.add_finals(&[tok("c", "1", 21_000)]);
        let segs = t.entries.iter().filter(|e| matches!(e, Entry::Seg(_))).count();
        assert_eq!(segs, 3);
        assert!(t.to_markdown().contains("話者番号が振り直されています"));
    }

    fn para(sp: &str, text: &str, pending: &str) -> DisplayPara {
        DisplayPara {
            speaker: Some(sp.into()),
            session: 1,
            label: format!("話者{sp}"),
            note: false,
            text: text.into(),
            pending: pending.into(),
            color: sp.parse().unwrap_or(0),
            clickable: true,
        }
    }

    #[test]
    fn display_splits_paragraphs_by_speaker() {
        let mut t = Transcript::new(PathBuf::from("x.md"), "m".into(), Dictionary::default());
        t.add_finals(&[tok("こんにちは", "1", 0)]);
        t.add_finals(&[tok("どうも", "2", 1000)]);
        // 確定前の中で話者が 2 → 1 と変わる
        t.set_nonfinal(vec![tok("はい", "2", 1500), tok("それでは", "1", 2000)]);
        let p = t.display_paras();
        assert_eq!(p, vec![para("1", "こんにちは", ""), para("2", "どうも", "はい"), para("1", "", "それでは")]);
    }

    #[test]
    fn display_merges_same_speaker_after_pause() {
        let mut t = Transcript::new(PathBuf::from("x.md"), "m".into(), Dictionary::default());
        t.add_finals(&[tok("a", "1", 0), tok("b", "1", 20_000)]);
        let p = t.display_paras();
        assert_eq!(p, vec![para("1", "ab", "")]);
    }

    #[test]
    fn speaker_names_apply_to_display_and_markdown() {
        let mut t = Transcript::new(PathBuf::from("x.md"), "m".into(), Dictionary::default());
        t.add_finals(&[tok("こんにちは", "1", 0)]);
        t.add_finals(&[tok("どうも", "2", 1000)]);
        t.set_nonfinal(vec![tok("はい", "1", 1500)]);
        assert_eq!(t.current_speakers(), vec!["1".to_string(), "2".to_string()]);
        // 途中から名前を付けても、それまでの発言にもさかのぼって付く
        t.names.insert((1, "1".into()), "田中".into());
        let p = t.display_paras();
        assert_eq!(p[0].label, "田中");
        assert_eq!(p[1].label, "話者2");
        assert_eq!(p[2].label, "田中");
        let md = t.to_markdown();
        assert!(md.contains("**[00:00] 田中**

こんにちは"), "{md}");
        assert!(md.contains("- 話者: 田中, 話者2"), "{md}");
        // 再接続後の同じ番号は別人扱い（名前は付かない）
        t.mark_reconnect("テスト");
        t.add_finals(&[tok("再開", "1", 5000)]);
        assert_eq!(t.display_paras().last().unwrap().label, "話者1");
        assert_eq!(t.current_speakers(), vec!["1".to_string()]);
    }

    #[test]
    fn replacing_dictionary_applies_retroactively() {
        let mut t = Transcript::new(std::env::temp_dir().join(format!("sc-dict-{}.md", std::process::id())), "m".into(), Dictionary::default());
        t.add_finals(&[tok("自称に足します", "1", 0)]);
        t.set_nonfinal(vec![tok("自称", "1", 500)]);
        assert_eq!(t.display_paras()[0].text, "自称に足します");
        assert_eq!(t.count_in_display("自称"), 2);
        t.set_dictionary(Dictionary { terms: vec![], replacements: vec![("自称".into(), "辞書".into())] });
        let p = t.display_paras();
        assert_eq!((p[0].text.as_str(), p[0].pending.as_str()), ("辞書に足します", "辞書"));
        assert!(t.to_markdown().contains("辞書に足します"));
        assert_eq!(t.count_in_display("自称"), 0);
        let _ = std::fs::remove_file(&t.path);
    }

    fn fillers() -> Vec<String> {
        crate::config::DEFAULT_FILLERS.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn detects_filler_only_segments() {
        let f = fillers();
        for t in ["はい。", "うん", "ええ、ええ、ええ。", "はい、はい。", "うーん。", "そうですね。はい。", " はい ！"] {
            assert!(is_filler(&f, t), "{t}");
        }
        for t in ["はい。承知しました。", "はい、大丈夫です。", "分かりました。", "", "。", "はいはいはい"] {
            assert!(!is_filler(&f, t), "{t}");
        }
        assert!(!is_filler(&[], "はい。"));
    }

    #[test]
    fn hides_filler_segments_from_display_and_markdown() {
        let mut t = Transcript::new(PathBuf::from("x.md"), "m".into(), Dictionary::default());
        t.set_fillers(fillers());
        t.add_finals(&[tok("では始めます。", "1", 0)]);
        t.add_finals(&[tok("はい。", "2", 1000)]);
        t.add_finals(&[tok("議題は二つです。", "1", 2000)]);
        t.add_finals(&[tok("はい。承知しました。", "2", 3000)]);
        let p = t.display_paras();
        // 相槌を消すと前後の同じ話者がつながる
        assert_eq!(p.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["では始めます。議題は二つです。", "はい。承知しました。"]);
        let md = t.to_markdown();
        assert!(!md.contains("**[00:01]"), "{md}");
        assert!(md.contains("**[00:03] 話者2**\n\nはい。承知しました。"), "{md}");
        assert_eq!(t.recent_text(600_000, 10_000).lines().count(), 3);
        // 消さない設定にすると戻る
        t.set_fillers(vec![]);
        assert!(t.to_markdown().contains("**[00:01] 話者2**\n\nはい。"));
    }

    #[test]
    fn recent_text_keeps_window_and_limit() {
        let mut t = Transcript::new(PathBuf::from("x.md"), "m".into(), Dictionary::default());
        t.add_finals(&[tok("むかしの話", "1", 0)]);
        t.add_finals(&[tok("さいきんの話", "2", 700_000)]);
        t.add_finals(&[tok("いまの話", "1", 710_000)]);
        let r = t.recent_text(600_000, 10_000);
        assert_eq!(r, "[11:40] 話者2: さいきんの話
[11:50] 話者1: いまの話");
        assert_eq!(t.recent_text(600_000, 20), "[11:50] 話者1: いまの話");
        assert!(t.final_chars() > 0);
    }
}

/// ファイル名に使えない文字を置き換える
pub fn sanitize_file_name(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '-' } else { c })
        .collect();
    t.trim().trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tag_tests {
    use super::*;

    #[test]
    fn set_tag_renames_file() {
        let dir = std::env::temp_dir().join(format!("live-caption-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut t = Transcript::new(new_path(&dir), "m".into(), Dictionary::default());
        t.save();
        let first = t.path.clone();
        t.set_tag(Some("projA/ハドル".into()));
        let name = t.path.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("projA-ハドル "), "{name}");
        assert!(name.ends_with(".md"));
        assert!(!first.exists() && t.path.exists());
        let md = std::fs::read_to_string(&t.path).unwrap();
        assert!(md.starts_with("# projA/ハドル "), "{md}");
        assert!(md.contains("- タグ: projA/ハドル"));
        // 変更・解除もできる
        t.set_tag(None);
        assert!(t.path.file_name().unwrap().to_string_lossy().starts_with("caption-"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
