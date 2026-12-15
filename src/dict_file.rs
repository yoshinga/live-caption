//! 辞書（Settings::dictionary_path の dictionary.json）への用語・置き換えの追加。
//! 読んだときの形式（項目の順番・省略のしかた）を崩さずに書き戻す（他のツールと同じファイルを共有できるように）。
//! 読み込んで何も変えずに書けば元と同じ内容になることをテストで確かめている。

use serde::{Deserialize, Serialize, Serializer};

use crate::config;

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct DictFile {
    pub terms: Vec<TermEntry>,
    pub fillers: Vec<String>,
    pub replacements: Vec<RepEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(from = "RawTerm")]
pub struct TermEntry {
    pub term: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawTerm {
    Plain(String),
    Full {
        term: String,
        #[serde(default)]
        category: String,
        #[serde(default)]
        disabled: bool,
    },
}

impl From<RawTerm> for TermEntry {
    fn from(t: RawTerm) -> Self {
        match t {
            RawTerm::Plain(term) => TermEntry { term, category: String::new(), disabled: false },
            RawTerm::Full { term, category, disabled } => TermEntry { term, category, disabled },
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(from = "RawRep")]
pub struct RepEntry {
    /// 1 つなら文字列、複数なら配列で書き出す
    #[serde(serialize_with = "ser_one_or_many")]
    pub from: Vec<String>,
    pub to: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

fn ser_one_or_many<S: Serializer>(v: &[String], s: S) -> Result<S::Ok, S::Error> {
    if v.len() == 1 {
        s.serialize_str(&v[0])
    } else {
        v.serialize(s)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawRep {
    Pair(String, String),
    Full {
        from: OneOrMany,
        to: String,
        #[serde(default)]
        category: String,
        #[serde(default)]
        disabled: bool,
    },
}

impl From<RawRep> for RepEntry {
    fn from(r: RawRep) -> Self {
        match r {
            RawRep::Pair(f, to) => RepEntry { from: vec![f], to, category: String::new(), disabled: false },
            RawRep::Full { from, to, category, disabled } => RepEntry {
                from: match from {
                    OneOrMany::One(f) => vec![f],
                    OneOrMany::Many(v) => v,
                },
                to,
                category,
                disabled,
            },
        }
    }
}

pub fn path() -> std::path::PathBuf {
    config::load_effective().dictionary_path()
}

pub fn parse(text: &str) -> Result<DictFile, String> {
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("辞書を読めません: {e}"))
}

pub fn read() -> Result<DictFile, String> {
    let p = path();
    match std::fs::read_to_string(&p) {
        Ok(t) => parse(&t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DictFile::default()),
        Err(e) => Err(format!("辞書を読めません: {e}")),
    }
}

fn write(d: &DictFile) -> Result<(), String> {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let json = serde_json::to_string_pretty(d).map_err(|e| e.to_string())?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| format!("辞書に書けません: {e}"))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("辞書に書けません: {e}"))
}

pub enum AddResult {
    Added,
    /// 既にある（その用語のカテゴリ）。無効になっていたものは有効に戻す
    Exists { category: String, reenabled: bool },
}

/// 同じ用語（大文字小文字は区別しない）を探す
pub fn find<'a>(d: &'a DictFile, term: &str) -> Option<&'a TermEntry> {
    let t = term.trim().to_lowercase();
    d.terms.iter().find(|e| e.term.to_lowercase() == t)
}

pub fn add_to(d: &mut DictFile, term: &str, category: &str) -> AddResult {
    let t = term.trim();
    let lower = t.to_lowercase();
    if let Some(e) = d.terms.iter_mut().find(|e| e.term.to_lowercase() == lower) {
        let reenabled = e.disabled;
        e.disabled = false;
        return AddResult::Exists { category: e.category.clone(), reenabled };
    }
    d.terms.push(TermEntry { term: t.to_string(), category: category.trim().to_string(), disabled: false });
    AddResult::Added
}

/// 用語を辞書ファイルに足す（直前に読み直すので、他の端末での変更を消さない）
pub fn add_term(term: &str, category: &str) -> Result<AddResult, String> {
    if term.trim().is_empty() {
        return Err("用語が空です".into());
    }
    let mut d = read()?;
    let r = add_to(&mut d, term, category);
    match &r {
        AddResult::Added | AddResult::Exists { reenabled: true, .. } => write(&d)?,
        _ => {}
    }
    Ok(r)
}

/// 使われているカテゴリを多い順に（用語と置き換え辞書の両方から）
pub fn categories(d: &DictFile) -> Vec<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    let all = d.terms.iter().map(|t| &t.category).chain(d.replacements.iter().map(|r| &r.category));
    for cat in all {
        if cat.is_empty() {
            continue;
        }
        match counts.iter_mut().find(|(c, _)| c == cat) {
            Some((_, n)) => *n += 1,
            None => counts.push((cat.clone(), 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    counts.into_iter().map(|(c, _)| c).collect()
}

/// 入力に似た登録済みの用語（部分一致、最大 n 件）
pub fn similar(d: &DictFile, term: &str, n: usize) -> Vec<TermEntry> {
    let t = term.trim().to_lowercase();
    if t.is_empty() {
        return Vec::new();
    }
    d.terms
        .iter()
        .filter(|e| {
            let l = e.term.to_lowercase();
            l != t && (l.contains(&t) || t.contains(&l))
        })
        .take(n)
        .cloned()
        .collect()
}

// ---- 置き換え辞書 ----

pub enum RepResult {
    /// 新しい項目として足した
    Added,
    /// 同じ「正」の項目に「誤」を足した
    Merged,
    /// すべて登録済み（無効だったものは有効に戻した）
    Exists { reenabled: bool },
    /// 別の「正」に置き換えていた「誤」を、この「正」に付け替えた（前の「正」）
    Moved { old_to: String },
}

/// 「誤」の入力を分ける（「、」「,」区切りで複数書ける）
pub fn split_froms(s: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for f in s.split(['、', ',', '，']).map(|x| x.trim()).filter(|x| !x.is_empty()) {
        if !v.iter().any(|y| y == f) {
            v.push(f.to_string());
        }
    }
    v
}

/// この「誤」を置き換えている項目（置き換えは大文字小文字を区別するので完全一致）
pub fn find_rep<'a>(d: &'a DictFile, from: &str) -> Option<&'a RepEntry> {
    let f = from.trim();
    d.replacements.iter().find(|r| r.from.iter().any(|x| x == f))
}

pub fn add_rep_to(d: &mut DictFile, froms: &[String], to: &str, category: &str) -> RepResult {
    let to = to.trim().to_string();
    let mut moved: Option<String> = None;
    let mut reenabled = false;
    let mut pending: Vec<String> = Vec::new();
    for f in froms {
        match d.replacements.iter().position(|r| r.from.iter().any(|x| x == f)) {
            Some(i) if d.replacements[i].to == to => {
                if d.replacements[i].disabled {
                    d.replacements[i].disabled = false;
                    reenabled = true;
                }
            }
            Some(i) => {
                // 別の「正」から外す（空になった項目は消す）
                moved = Some(d.replacements[i].to.clone());
                d.replacements[i].from.retain(|x| x != f);
                if d.replacements[i].from.is_empty() {
                    d.replacements.remove(i);
                }
                pending.push(f.clone());
            }
            None => pending.push(f.clone()),
        }
    }
    if pending.is_empty() {
        return RepResult::Exists { reenabled };
    }
    let merged = match d.replacements.iter_mut().find(|r| r.to == to && !r.disabled) {
        Some(r) => {
            r.from.extend(pending);
            true
        }
        None => {
            d.replacements.push(RepEntry { from: pending, to, category: category.trim().to_string(), disabled: false });
            false
        }
    };
    match (moved, merged) {
        (Some(old_to), _) => RepResult::Moved { old_to },
        (None, true) => RepResult::Merged,
        (None, false) => RepResult::Added,
    }
}

/// 置き換えを辞書ファイルに足す（直前に読み直すので、他の端末での変更を消さない）
pub fn add_replacement(froms: &[String], to: &str, category: &str) -> Result<RepResult, String> {
    if froms.is_empty() {
        return Err("「誤」が空です".into());
    }
    if to.trim().is_empty() {
        return Err("「正」が空です".into());
    }
    if froms.iter().any(|f| f == to.trim()) {
        return Err("「誤」と「正」が同じです".into());
    }
    let mut d = read()?;
    let r = add_rep_to(&mut d, froms, to, category);
    if !matches!(r, RepResult::Exists { reenabled: false }) {
        write(&d)?;
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_replacements_in_shared_format() {
        let mut d = parse(r#"{"terms":[],"fillers":[],"replacements":[{"from":"看板","to":"kanban"},{"from":["自称","事象"],"to":"辞書","category":"一般語"},{"from":"旧","to":"古","disabled":true}]}"#).unwrap();
        assert_eq!(split_froms(" 寺社、時差 ,寺社"), vec!["寺社", "時差"]);
        assert!(matches!(add_rep_to(&mut d, &["佐藤".into()], "佐東", "人名"), RepResult::Added));
        assert!(matches!(add_rep_to(&mut d, &["地図".into()], "辞書", ""), RepResult::Merged));
        assert!(matches!(add_rep_to(&mut d, &["看板".into()], "kanban", ""), RepResult::Exists { reenabled: false }));
        assert!(matches!(add_rep_to(&mut d, &["旧".into()], "古", ""), RepResult::Exists { reenabled: true }));
        // 「看板」を別の「正」に付け替えると、元の項目は空になって消える
        assert!(matches!(add_rep_to(&mut d, &["看板".into()], "カンバン", ""), RepResult::Moved { ref old_to } if old_to == "kanban"));
        let json = serde_json::to_string(&d).unwrap();
        assert!(!json.contains(r#""to":"kanban""#), "{json}");
        assert!(json.contains(r#"{"from":["自称","事象","地図"],"to":"辞書","category":"一般語"}"#), "{json}");
        assert!(json.contains(r#"{"from":"佐藤","to":"佐東","category":"人名"}"#), "{json}");
        assert!(json.contains(r#"{"from":"看板","to":"カンバン"}"#), "{json}");
        assert_eq!(find_rep(&d, "地図").map(|r| r.to.as_str()), Some("辞書"));
    }

    #[test]
    fn roundtrip_keeps_format() {
        // 読んでそのまま書いたら同じ内容になること（形式を壊さない保証）
        let text = r#"{
  "terms": [
    {
      "term": "Claude"
    },
    {
      "term": "サンプル商事",
      "category": "会社"
    },
    {
      "term": "Grok",
      "disabled": true
    }
  ],
  "fillers": [
    "えー"
  ],
  "replacements": [
    {
      "from": "看板",
      "to": "kanban"
    },
    {
      "from": [
        "自称",
        "事象"
      ],
      "to": "辞書",
      "category": "一般語"
    }
  ]
}"#;
        let d = parse(text).unwrap();
        let out = serde_json::to_string_pretty(&d).unwrap();
        assert_eq!(out.trim(), text.trim());
    }

    #[test]
    fn adds_and_detects_existing() {
        let mut d = parse(r#"{"terms":[{"term":"Claude","category":"AIモデル名"},{"term":"Grok","disabled":true}],"fillers":[],"replacements":[{"from":"看板","to":"kanban"}]}"#).unwrap();
        assert!(matches!(add_to(&mut d, " サンプル商事 ", "会社・案件"), AddResult::Added));
        assert_eq!(d.terms.last().unwrap(), &TermEntry { term: "サンプル商事".into(), category: "会社・案件".into(), disabled: false });
        assert!(matches!(add_to(&mut d, "claude", ""), AddResult::Exists { reenabled: false, .. }));
        assert!(matches!(add_to(&mut d, "grok", ""), AddResult::Exists { reenabled: true, .. }));
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains(r#"{"from":"看板","to":"kanban"}"#), "{json}");
        assert!(json.contains(r#"{"term":"サンプル商事","category":"会社・案件"}"#), "{json}");
    }

    #[test]
    fn lists_categories_and_similar() {
        let d = parse(r#"{"terms":[{"term":"Claude","category":"AI"},{"term":"Claude Code","category":"ツール"},{"term":"Gemini","category":"AI"}]}"#).unwrap();
        assert_eq!(categories(&d), vec!["AI", "ツール"]);
        let s: Vec<_> = similar(&d, "claude", 5).into_iter().map(|e| e.term).collect();
        assert_eq!(s, vec!["Claude Code"]);
    }
}
