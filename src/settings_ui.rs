//! 設定ウィンドウ。字幕ウィンドウと同じダークの配色で、すべて自前で描く（入力欄だけ標準の EDIT）。
//!
//! - 左: ナビゲーション（表示 / 文字起こし / トピック要約 / 議事録 / 保存先・辞書 / タグ別 / このアプリについて）
//! - 右: ページの見出しと、設定ごとのカード。変更はその場で保存する（「保存」ボタンは無い）
//!   - トグル・スライダー・マイクの選択は、操作した瞬間に保存して反映
//!   - 文字の入力欄は Enter か、欄から離れたときに保存。APIキーは「保存」ボタンか Enter
//! - 保存したら下に「保存しました」を短く出す
//!
//! 描画は 1 回のレイアウトで「表示リスト」（Elem の並び）を作り、それを描く・当たり判定に使う。

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Once;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::{
    GdipAddPathArc, GdipAddPathPolygon, GdipAddPathRectangle, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDrawPath, GdipFillEllipse, GdipFillPath, GdipSetPixelOffsetMode, GdipSetSmoothingMode, GdiplusStartup, GdiplusStartupInput, GpBrush, GpGraphics, GpPath, PointF, FillModeAlternate, PixelOffsetModeHalf, SmoothingModeAntiAlias, UnitPixel,
};
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, Settings, TagProfile};
use crate::secret::KeySource;
use crate::util::{app_dir, wide};
use crate::{audio, dict_file, minutes, openrouter, prompt_editor, secret};

const CLASS: PCWSTR = w!("LiveCaptionSettings");

pub const FONT_MIN: i32 = 10;
pub const FONT_MAX: i32 = 48;
const OPACITY_MIN_PCT: i32 = 25;

/// 設定のページ
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Display = 0,
    Soniox = 1,
    Summary = 2,
    Minutes = 3,
    Files = 4,
    Tags = 5,
    About = 6,
}

impl Page {
    fn from_index(i: usize) -> Page {
        match i {
            1 => Page::Soniox,
            2 => Page::Summary,
            3 => Page::Minutes,
            4 => Page::Files,
            5 => Page::Tags,
            6 => Page::About,
            _ => Page::Display,
        }
    }
}

/// (ページ, 名前, アイコン（Segoe Fluent Icons / MDL2 Assets のコードポイント）)
const PAGES: [(Page, &str, char); 7] = [
    (Page::Display, "表示", '\u{E790}'),
    (Page::Soniox, "文字起こし", '\u{E720}'),
    (Page::Summary, "トピック要約", '\u{E8FD}'),
    (Page::Minutes, "議事録", '\u{E8A5}'),
    (Page::Files, "保存先・辞書", '\u{E8B7}'),
    (Page::Tags, "タグ別", '\u{E8EC}'),
    (Page::About, "このアプリについて", '\u{E946}'),
];

// ---- 配色（字幕ウィンドウに合わせたダーク） ----

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const BG: COLORREF = rgb(24, 25, 30);
const NAV_BG: COLORREF = rgb(30, 31, 37);
const NAV_HOVER: COLORREF = rgb(38, 40, 48);
const NAV_SEL: COLORREF = rgb(45, 48, 58);
const CARD: COLORREF = rgb(35, 37, 44);
const CARD_HOVER: COLORREF = rgb(41, 43, 51);
const CARD_BORDER: COLORREF = rgb(46, 48, 57);
const INPUT_BG: COLORREF = rgb(26, 27, 33);
const INPUT_BORDER: COLORREF = rgb(66, 69, 82);
const FG: COLORREF = rgb(236, 237, 242);
const FG2: COLORREF = rgb(164, 167, 182);
const FG3: COLORREF = rgb(120, 123, 138);
const ACCENT: COLORREF = rgb(125, 180, 255);
const ACCENT_HOVER: COLORREF = rgb(150, 196, 255);
const ON_ACCENT: COLORREF = rgb(14, 22, 38);
const OK: COLORREF = rgb(96, 206, 140);
const WARN: COLORREF = rgb(240, 184, 82);
const DANGER: COLORREF = rgb(240, 110, 110);
const TOGGLE_OFF: COLORREF = rgb(70, 73, 86);
const BTN: COLORREF = rgb(48, 51, 61);
const BTN_HOVER: COLORREF = rgb(58, 61, 73);
const PREVIEW_BG: COLORREF = rgb(30, 31, 37);
const SPEAKER1: COLORREF = rgb(120, 176, 255);
const SPEAKER2: COLORREF = rgb(112, 214, 150);

// ---- 寸法（96dpi 換算） ----

const CLIENT_W: f32 = 820.0;
const CLIENT_H: f32 = 680.0;
const NAV_W: f32 = 232.0;
const CX: f32 = NAV_W + 28.0;
const CW: f32 = CLIENT_W - CX - 28.0;
const CARD_PAD: f32 = 16.0;
const GAP: f32 = 6.0;

const TIMER_TOAST: usize = 1;
const WM_APP_EDIT_ENTER: u32 = WM_APP + 1;
const WM_APP_EDIT_ESC: u32 = WM_APP + 2;
const WM_MOUSELEAVE_: u32 = 0x02A3;

// ---- 操作できるもの ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tog {
    Capture,
    Summary,
    Minutes,
    UseDict,
    Fillers,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sld {
    Font,
    Opacity,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Btn {
    SxSave,
    SxDelete,
    OrSave,
    OrDelete,
    OutBrowse,
    OutOpen,
    OutReset,
    DictBrowse,
    DictReset,
    OpenAppDir,
    OpenLog,
    SonioxConsole,
    OpenRouterKeys,
    PromptEdit,
    MinBrowse,
    MinOpen,
    MinReset,
    TagOutBrowse,
    TagDictBrowse,
    TagPromptBrowse,
    TagPromptEdit,
    TagMinBrowse,
    FillersEdit,
}

/// 押すと選択肢のメニューが開くもの
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dd {
    Mic,
    /// タグ別ページで設定するタグ
    Tag,
    /// タグ別: 議事録を自動で作るか（既定 / オン / オフ）
    TagMinutes,
    /// タグ別: トピック要約（既定 / オン / オフ）
    TagSummary,
    /// タグ別: 辞書を使うか（既定 / オン / オフ）
    TagUseDict,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Nav(usize),
    Toggle(Tog),
    Slider(Sld),
    Button(Btn),
    Drop(Dd),
}

/// 入力欄（標準の EDIT）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ed {
    SxKey = 0,
    OrKey = 1,
    OrModel = 2,
    OutDir = 3,
    DictPath = 4,
    MinModel = 5,
    MinDir = 6,
    TagOutDir = 7,
    TagDictPath = 8,
    TagPrompt = 9,
    TagMinDir = 10,
}
const NEDITS: usize = 11;
const EDITS: [(Ed, Page, bool); NEDITS] = [
    (Ed::SxKey, Page::Soniox, true),
    (Ed::OrKey, Page::Summary, true),
    (Ed::OrModel, Page::Summary, false),
    (Ed::OutDir, Page::Files, false),
    (Ed::DictPath, Page::Files, false),
    (Ed::MinModel, Page::Minutes, false),
    (Ed::MinDir, Page::Minutes, false),
    (Ed::TagOutDir, Page::Tags, false),
    (Ed::TagDictPath, Page::Tags, false),
    (Ed::TagPrompt, Page::Tags, false),
    (Ed::TagMinDir, Page::Tags, false),
];
const EDIT_ID_BASE: i32 = 500;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BtnStyle {
    Accent,
    Normal,
    Link,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fnt {
    AppName,
    Title,
    Section,
    Body,
    BodyStrong,
    Small,
    Icon,
    IconSmall,
    IconBig,
    Big,
}

#[derive(Clone, Copy)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    fn new(x: f32, y: f32, w: f32, h: f32) -> R {
        R { x, y, w, h }
    }
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

enum Elem {
    Fill { r: R, c: COLORREF },
    Round { r: R, rad: f32, c: COLORREF, border: Option<COLORREF> },
    /// 設定 1 件分のカード。act があれば、カード全体がその操作の当たり判定になる（トグルの行など）
    Card { r: R, act: Option<Act> },
    Text { r: R, s: String, f: Fnt, c: COLORREF, flags: DRAW_TEXT_FORMAT },
    Nav { r: R, i: usize },
    Toggle { r: R, t: Tog, on: bool },
    Slider { r: R, s: Sld, min: i32, max: i32, v: i32 },
    Button { r: R, b: Btn, label: String, style: BtnStyle },
    Dropdown { r: R, label: String, dd: Dd },
    Input { r: R, e: Ed },
    Dot { r: R, c: COLORREF },
    Preview { r: R },
}

impl Elem {
    fn act(&self) -> Option<(R, Act)> {
        match self {
            Elem::Card { r, act: Some(a) } => Some((*r, *a)),
            Elem::Nav { r, i } => Some((*r, Act::Nav(*i))),
            Elem::Toggle { r, t, .. } => Some((*r, Act::Toggle(*t))),
            Elem::Slider { r, s, .. } => Some((R::new(r.x - 8.0, r.y - 10.0, r.w + 16.0, r.h + 20.0), Act::Slider(*s))),
            Elem::Button { r, b, .. } => Some((*r, Act::Button(*b))),
            Elem::Dropdown { r, dd, .. } => Some((*r, Act::Drop(*dd))),
            _ => None,
        }
    }
}

struct Fonts {
    app: HFONT,
    title: HFONT,
    section: HFONT,
    body: HFONT,
    body_strong: HFONT,
    small: HFONT,
    icon: HFONT,
    icon_small: HFONT,
    icon_big: HFONT,
    big: HFONT,
}

impl Fonts {
    fn get(&self, f: Fnt) -> HFONT {
        match f {
            Fnt::AppName => self.app,
            Fnt::Title => self.title,
            Fnt::Section => self.section,
            Fnt::Body => self.body,
            Fnt::BodyStrong => self.body_strong,
            Fnt::Small => self.small,
            Fnt::Icon => self.icon,
            Fnt::IconSmall => self.icon_small,
            Fnt::IconBig => self.icon_big,
            Fnt::Big => self.big,
        }
    }
    fn all(&self) -> [HFONT; 10] {
        [self.app, self.title, self.section, self.body, self.body_strong, self.small, self.icon, self.icon_small, self.icon_big, self.big]
    }
}

struct St {
    hwnd: HWND,
    k: f32,
    page: Page,
    hover: Option<Act>,
    pressed: Option<Act>,
    drag: Option<Sld>,
    s: Settings,
    mics: Vec<(String, String)>,
    edits: [HWND; NEDITS],
    /// 欄から離れたときに保存するか判断するため、最後に保存した値を覚えておく
    edit_saved: [String; NEDITS],
    /// タグ別ページで設定しているタグ
    tag_sel: Option<String>,
    elems: Vec<Elem>,
    toast: Option<(String, bool)>,
    fonts: Fonts,
    edit_brush: HBRUSH,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

static HWND_SETTINGS: AtomicIsize = AtomicIsize::new(0);
static GDIP: Once = Once::new();

fn with_st<T>(f: impl FnOnce(&mut St) -> T) -> Option<T> {
    ST.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn opacity_to_pct(o: u8) -> i32 {
    ((o as f32 / 255.0) * 100.0).round() as i32
}

fn pct_to_opacity(p: i32) -> u8 {
    ((p.clamp(OPACITY_MIN_PCT, 100) as f32 / 100.0) * 255.0).round() as u8
}

// ============================================================================
// 開く・閉じる
// ============================================================================

/// 開く（既に開いていればそのページに切り替えて前に出す）
pub fn open(owner: HWND, page: Page) {
    unsafe {
        let existing = HWND_SETTINGS.load(Ordering::Relaxed);
        if existing != 0 {
            let h = HWND(existing as *mut _);
            set_page(page);
            let _ = ShowWindow(h, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(h);
            return;
        }
        GDIP.call_once(|| {
            let mut token = 0usize;
            let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
            let _ = GdiplusStartup(&mut token, &input, std::ptr::null_mut());
        });
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH::default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        // 字幕ウィンドウのあるモニターの中央に出す
        let k = GetDpiForWindow(owner).max(96) as f32 / 96.0;
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex = WS_EX_TOPMOST;
        let mut r = RECT { left: 0, top: 0, right: (CLIENT_W * k) as i32, bottom: (CLIENT_H * k) as i32 };
        let _ = AdjustWindowRectEx(&mut r, style, false, ex);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST), &mut mi);
        let wa = mi.rcWork;
        let x = wa.left + ((wa.right - wa.left) - w).max(0) / 2;
        let y = wa.top + ((wa.bottom - wa.top) - h).max(0) / 2;

        let s = config::load();
        let hwnd = CreateWindowExW(ex, CLASS, w!("Live Caption の設定"), style, x, y, w, h, Some(owner), None, Some(hinst), None).unwrap_or_default();
        if hwnd.0.is_null() {
            return;
        }
        // タイトルバーもダークにして、本文と同じ色にする（Windows 11。10 では無視される）
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
        let cap = NAV_BG;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &cap as *const _ as *const _, 4);
        let border = CARD_BORDER;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, 4);
        crate::ui::apply_capture_affinity(hwnd);

        let k = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        let fonts = make_fonts(k);
        let edit_brush = CreateSolidBrush(INPUT_BG);
        let mut edits = [HWND::default(); NEDITS];
        for (i, (_, _, password)) in EDITS.iter().enumerate() {
            let style = WS_CHILD | WS_TABSTOP | WINDOW_STYLE(0x0080 /* ES_AUTOHSCROLL */ | if *password { 0x0020 /* ES_PASSWORD */ } else { 0 });
            let e = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                PCWSTR::null(),
                style,
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU((EDIT_ID_BASE + i as i32) as isize as *mut _)),
                Some(hinst),
                None,
            )
            .unwrap_or_default();
            SendMessageW(e, WM_SETFONT, Some(WPARAM(fonts.body.0 as usize)), Some(LPARAM(1)));
            // 左右に少し余白
            let m = (6.0 * k) as usize;
            SendMessageW(e, 0x00D3 /* EM_SETMARGINS */, Some(WPARAM(3)), Some(LPARAM((m | (m << 16)) as isize)));
            let _ = SetWindowSubclass(e, Some(edit_subclass), i + 1, 0);
            edits[i] = e;
        }
        let edit_saved = [
            String::new(),
            String::new(),
            s.summary_model.clone(),
            s.output_dir.clone(),
            s.dictionary_path.clone(),
            s.minutes_model.clone(),
            s.minutes_dir.clone(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ];
        set_edit_text(edits[Ed::OrModel as usize], &s.summary_model);
        set_edit_text(edits[Ed::OutDir as usize], &s.output_dir);
        set_edit_text(edits[Ed::DictPath as usize], &s.dictionary_path);
        set_edit_text(edits[Ed::MinModel as usize], &s.minutes_model);
        set_edit_text(edits[Ed::MinDir as usize], &s.minutes_dir);
        let cues = [
            "新しいキーを貼り付け".to_string(),
            "新しいキーを貼り付け".to_string(),
            "例: deepseek/deepseek-v4.1-flash".to_string(),
            format!("既定: {}", Settings { output_dir: String::new(), ..s.clone() }.output_dir().display()),
            format!("既定: {}", Settings { dictionary_path: String::new(), ..s.clone() }.dictionary_path().display()),
            "例: deepseek/deepseek-v4.1-flash".to_string(),
            "空なら文字起こしと同じフォルダ".to_string(),
            "空なら既定の保存先".to_string(),
            "空なら既定の辞書".to_string(),
            "空なら既定のプロンプト".to_string(),
            "空なら既定の保存先".to_string(),
        ];
        for (e, cue) in edits.iter().zip(cues.iter()) {
            let t = wide(cue);
            SendMessageW(*e, 0x1501 /* EM_SETCUEBANNER */, Some(WPARAM(1)), Some(LPARAM(t.as_ptr() as isize)));
        }

        ST.with(|c| {
            *c.borrow_mut() = Some(St {
                hwnd,
                k,
                page,
                hover: None,
                pressed: None,
                drag: None,
                s,
                mics: audio::list_capture_devices(),
                edits,
                edit_saved,
                tag_sel: None,
                elems: Vec::new(),
                toast: None,
                fonts,
                edit_brush,
            })
        });
        HWND_SETTINGS.store(hwnd.0 as isize, Ordering::Relaxed);
        select_tag(None);
        relayout();
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 設定ウィンドウが開いていれば、画面共有の設定を当て直す
pub fn reapply_capture_affinity() {
    let h = HWND_SETTINGS.load(Ordering::Relaxed);
    if h != 0 {
        crate::ui::apply_capture_affinity(HWND(h as *mut _));
    }
}

/// Ctrl+ホイールで変えたとき、開いている設定ウィンドウの表示も合わせる
pub fn sync_font(v: i32) {
    if with_st(|st| st.s.font_size = v).is_some() {
        relayout();
    }
}

unsafe fn make_fonts(k: f32) -> Fonts {
    let px = |v: f32| (v * k).round() as i32;
    let ui = |size: f32, weight: i32| {
        CreateFontW(
            -px(size),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Yu Gothic UI"),
        )
    };
    let icon_face = icon_font_face();
    let icon = |size: f32| {
        let f = wide(icon_face);
        CreateFontW(
            -px(size),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(f.as_ptr()),
        )
    };
    Fonts {
        app: ui(15.0, 700),
        title: ui(24.0, 700),
        section: ui(13.0, 700),
        body: ui(14.0, 400),
        body_strong: ui(14.0, 600),
        small: ui(12.0, 400),
        icon: icon(16.0),
        icon_small: icon(12.0),
        icon_big: icon(24.0),
        big: ui(20.0, 700),
    }
}

/// アイコン用フォント。Windows 11 は Segoe Fluent Icons、10 は Segoe MDL2 Assets
fn icon_font_face() -> &'static str {
    unsafe {
        let f = CreateFontW(-16, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe Fluent Icons"));
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, f.into());
        let mut buf = [0u16; 64];
        let n = GetTextFaceW(dc, Some(&mut buf));
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(f.into());
        let face = String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
        if face.eq_ignore_ascii_case("Segoe Fluent Icons") {
            "Segoe Fluent Icons"
        } else {
            "Segoe MDL2 Assets"
        }
    }
}

unsafe fn set_edit_text(e: HWND, s: &str) {
    let t = wide(s);
    let _ = SetWindowTextW(e, PCWSTR(t.as_ptr()));
}

/// 入力欄の文字列を取り出す。読み取りに使ったバッファは消しておく
unsafe fn edit_text(e: HWND) -> String {
    let n = GetWindowTextLengthW(e);
    let mut buf = vec![0u16; n as usize + 1];
    let got = GetWindowTextW(e, &mut buf);
    let s = String::from_utf16_lossy(&buf[..got as usize]);
    buf.iter_mut().for_each(|c| *c = 0);
    s
}

fn set_page(page: Page) {
    let changed = with_st(|st| {
        let c = st.page != page;
        st.page = page;
        st.toast = None;
        c
    })
    .unwrap_or(false);
    if changed {
        if let Some(h) = with_st(|st| st.hwnd) {
            // 入力中の欄があれば保存してから切り替える（フォーカスを外すと EN_KILLFOCUS で保存される）
            unsafe {
                let _ = SetFocus(Some(h));
            }
        }
        relayout();
    }
}

// ============================================================================
// レイアウト
// ============================================================================

/// 表示リストを作り直し、入力欄を配置して再描画する
fn relayout() {
    let Some((hwnd, edits, places)) = with_st(|st| {
        let (elems, places) = build(st);
        st.elems = elems;
        (st.hwnd, st.edits, places)
    }) else {
        return;
    };
    unsafe {
        let k = with_st(|st| st.k).unwrap_or(1.0);
        for (i, e) in edits.iter().enumerate() {
            match places.iter().find(|(ed, _)| *ed as usize == i) {
                Some((_, r)) => {
                    // 角丸の入力枠の内側に、EDIT を縦中央で置く
                    let line_h = (20.0 * k).round();
                    let x = ((r.x + 4.0) * k).round() as i32;
                    let w = ((r.w - 8.0) * k).round() as i32;
                    let y = (r.y * k + (r.h * k - line_h) / 2.0).round() as i32;
                    let _ = SetWindowPos(*e, None, x, y, w, line_h as i32, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                }
                None => {
                    let _ = ShowWindow(*e, SW_HIDE);
                }
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 文字の幅（96dpi 換算）
fn text_w(st: &St, f: Fnt, s: &str) -> f32 {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, st.fonts.get(f).into());
        let t: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &t, &mut sz);
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        sz.cx as f32 / st.k
    }
}

/// 折り返した文字の高さ（96dpi 換算）
fn text_h(st: &St, f: Fnt, s: &str, width: f32) -> f32 {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, st.fonts.get(f).into());
        let mut t: Vec<u16> = s.encode_utf16().collect();
        let mut rc = RECT { left: 0, top: 0, right: (width * st.k) as i32, bottom: 0 };
        DrawTextW(dc, &mut t, &mut rc, DT_WORDBREAK | DT_CALCRECT | DT_NOPREFIX);
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        rc.bottom as f32 / st.k
    }
}

struct Lay<'a> {
    st: &'a St,
    out: Vec<Elem>,
    places: Vec<(Ed, R)>,
    y: f32,
}

const LEFT: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_SINGLELINE.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0);
const RIGHT: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_RIGHT.0 | DT_SINGLELINE.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0);
const CENTER: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_SINGLELINE.0 | DT_VCENTER.0 | DT_NOPREFIX.0);
const WRAP: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_WORDBREAK.0 | DT_NOPREFIX.0);

impl Lay<'_> {
    fn text(&mut self, r: R, s: impl Into<String>, f: Fnt, c: COLORREF, flags: DRAW_TEXT_FORMAT) {
        self.out.push(Elem::Text { r, s: s.into(), f, c, flags });
    }

    /// セクションの小見出し
    fn section(&mut self, s: &str) {
        self.y += 14.0;
        self.text(R::new(CX + 2.0, self.y, CW, 20.0), s, Fnt::Section, FG2, LEFT);
        self.y += 26.0;
    }

    /// カードの見出しと説明を描き、説明の下端の y を返す。右に controls_w だけ空ける
    fn card_head(&mut self, y: f32, icon: Option<char>, title: &str, desc: &str, controls_w: f32) -> f32 {
        let mut x = CX + CARD_PAD;
        if let Some(ic) = icon {
            self.text(R::new(x, y, 20.0, 22.0), ic.to_string(), Fnt::Icon, FG2, LEFT);
            x += 32.0;
        }
        let tw = CX + CW - CARD_PAD - controls_w - x;
        self.text(R::new(x, y, tw, 22.0), title, Fnt::Body, FG, LEFT);
        if desc.is_empty() {
            return y + 22.0;
        }
        let dh = text_h(self.st, Fnt::Small, desc, tw);
        self.text(R::new(x, y + 23.0, tw, dh + 2.0), desc, Fnt::Small, FG2, WRAP);
        y + 23.0 + dh
    }

    /// トグルの行（カード全体を押せる）
    fn toggle_row(&mut self, icon: Option<char>, title: &str, desc: &str, t: Tog, on: bool) {
        let top = self.y;
        let (ci, _) = self.begin_card();
        let bottom = self.card_head(top + CARD_PAD, icon, title, desc, 110.0) + CARD_PAD;
        let h = (bottom - top).max(64.0);
        if let Elem::Card { r, act } = &mut self.out[ci] {
            r.h = h;
            *act = Some(Act::Toggle(t));
        }
        let label = if on { "オン" } else { "オフ" };
        self.text(R::new(CX + CW - CARD_PAD - 104.0, top, 50.0, h), label, Fnt::Body, FG2, RIGHT);
        self.out.push(Elem::Toggle { r: R::new(CX + CW - CARD_PAD - 44.0, top + h / 2.0 - 10.0, 44.0, 20.0), t, on });
        self.y += h + GAP;
    }

    /// 中身を後から積むカード。begin で始めて end で閉じる
    fn begin_card(&mut self) -> (usize, f32) {
        self.out.push(Elem::Card { r: R::new(CX, self.y, CW, 0.0), act: None });
        (self.out.len() - 1, self.y)
    }

    fn end_card(&mut self, (i, top): (usize, f32), bottom: f32) {
        let h = bottom - top;
        if let Elem::Card { r, .. } = &mut self.out[i] {
            r.h = h;
        }
        self.y = bottom + GAP;
    }

    fn button(&mut self, x: f32, y: f32, label: &str, b: Btn, style: BtnStyle) -> f32 {
        let w = match style {
            BtnStyle::Link => text_w(self.st, Fnt::Body, label) + 4.0,
            _ => text_w(self.st, Fnt::Body, label) + 32.0,
        };
        self.out.push(Elem::Button { r: R::new(x, y, w, 32.0), b, label: label.to_string(), style });
        w
    }

    /// 状態のバッジ（色付きの点＋文字）。右端を right に合わせて置き、幅を返す
    fn badge(&mut self, right: f32, y: f32, c: COLORREF, s: &str) -> f32 {
        let tw = text_w(self.st, Fnt::Small, s);
        let w = tw + 30.0;
        let x = right - w;
        self.out.push(Elem::Round { r: R::new(x, y, w, 24.0), rad: 12.0, c: BG, border: Some(CARD_BORDER) });
        self.out.push(Elem::Dot { r: R::new(x + 10.0, y + 8.0, 8.0, 8.0), c });
        self.text(R::new(x + 22.0, y, tw + 4.0, 24.0), s, Fnt::Small, FG, LEFT);
        w
    }

    fn input(&mut self, r: R, e: Ed) {
        self.out.push(Elem::Input { r, e });
        self.places.push((e, r));
    }
}

fn build(st: &St) -> (Vec<Elem>, Vec<(Ed, R)>) {
    let mut l = Lay { st, out: Vec::new(), places: Vec::new(), y: 0.0 };

    // ---- 左のナビゲーション ----
    l.out.push(Elem::Fill { r: R::new(0.0, 0.0, CLIENT_W, CLIENT_H), c: BG });
    l.out.push(Elem::Fill { r: R::new(0.0, 0.0, NAV_W, CLIENT_H), c: NAV_BG });
    l.out.push(Elem::Round { r: R::new(20.0, 22.0, 36.0, 36.0), rad: 10.0, c: ACCENT, border: None });
    l.text(R::new(20.0, 22.0, 36.0, 36.0), '\u{E8C1}'.to_string(), Fnt::Icon, ON_ACCENT, CENTER);
    l.text(R::new(66.0, 20.0, NAV_W - 76.0, 22.0), "Live Caption", Fnt::AppName, FG, LEFT);
    l.text(R::new(66.0, 40.0, NAV_W - 76.0, 18.0), "設定", Fnt::Small, FG2, LEFT);
    for (i, _) in PAGES.iter().enumerate() {
        l.out.push(Elem::Nav { r: R::new(10.0, 84.0 + i as f32 * 44.0, NAV_W - 20.0, 40.0), i });
    }
    l.text(R::new(20.0, CLIENT_H - 40.0, NAV_W - 30.0, 20.0), format!("v{}・非公式アプリ", env!("CARGO_PKG_VERSION")), Fnt::Small, FG3, LEFT);

    // ---- ページの見出し ----
    let (title, sub) = match st.page {
        Page::Display => ("表示", "字幕ウィンドウの見た目です。変更はすぐに反映されます。"),
        Page::Soniox => ("文字起こし", "Soniox のリアルタイム音声認識に使う APIキーとマイクです。"),
        Page::Summary => ("トピック要約", "記録中に、いま話している話題を AI が 1 文で要約します。"),
        Page::Minutes => ("議事録", "記録を止めて保存したあと、文字起こしから AI が議事録を作ります。"),
        Page::Files => ("保存先・辞書", "文字起こしの保存先と、認識を助ける辞書の場所です。"),
        Page::Tags => ("タグ別", "タグごとに設定を変えられます。空欄・「既定」の項目は、ほかのページの設定を使います。"),
        Page::About => ("このアプリについて", "バージョン・外部に送るデータ・関連フォルダです。"),
    };
    l.text(R::new(CX, 22.0, CW, 34.0), title, Fnt::Title, FG, LEFT);
    l.text(R::new(CX, 58.0, CW, 20.0), sub, Fnt::Small, FG2, LEFT);
    l.y = 92.0;

    match st.page {
        Page::Display => page_display(&mut l),
        Page::Soniox => page_soniox(&mut l),
        Page::Summary => page_summary(&mut l),
        Page::Minutes => page_minutes(&mut l),
        Page::Files => page_files(&mut l),
        Page::Tags => page_tags(&mut l),
        Page::About => page_about(&mut l),
    }

    // ---- 保存のお知らせ ----
    if let Some((msg, ok)) = &st.toast {
        let tw = text_w(st, Fnt::Body, msg);
        let w = tw + 52.0;
        let x = CX + (CW - w) / 2.0;
        let y = CLIENT_H - 56.0;
        l.out.push(Elem::Round { r: R::new(x, y, w, 36.0), rad: 18.0, c: rgb(44, 47, 57), border: Some(rgb(62, 65, 78)) });
        let (ic, c) = if *ok { ('\u{E73E}', OK) } else { ('\u{E7BA}', WARN) };
        l.text(R::new(x + 14.0, y, 16.0, 36.0), ic.to_string(), Fnt::IconSmall, c, LEFT);
        l.text(R::new(x + 36.0, y, tw + 4.0, 36.0), msg.clone(), Fnt::Body, FG, LEFT);
    }

    (l.out, l.places)
}

fn page_display(l: &mut Lay) {
    let st = l.st;
    let s = &st.s;
    // プレビュー
    l.out.push(Elem::Preview { r: R::new(CX, l.y, CW, 112.0) });
    l.y += 112.0 + GAP + 4.0;

    for (sld, title, desc, v, unit, min, max) in [
        (Sld::Font, "文字サイズ", "字幕の上で Ctrl+ホイールでも変えられます", s.font_size.clamp(FONT_MIN, FONT_MAX), "px", FONT_MIN, FONT_MAX),
        (Sld::Opacity, "背景の濃さ", "低くすると、字幕の後ろが透けて見えます", opacity_to_pct(s.opacity), "%", OPACITY_MIN_PCT, 100),
    ] {
        let c = l.begin_card();
        let y0 = l.y + CARD_PAD;
        let icon = if sld == Sld::Font { '\u{E8D2}' } else { '\u{E793}' };
        let bottom = l.card_head(y0, Some(icon), title, desc, 80.0);
        l.text(R::new(CX + CW - CARD_PAD - 80.0, y0, 80.0, 22.0), format!("{v} {unit}"), Fnt::BodyStrong, FG, RIGHT);
        let sy = bottom + 16.0;
        l.out.push(Elem::Slider { r: R::new(CX + CARD_PAD + 32.0, sy, CW - CARD_PAD * 2.0 - 32.0, 4.0), s: sld, min, max, v });
        l.end_card(c, sy + 4.0 + CARD_PAD + 4.0);
    }

    l.section("プライバシー");
    l.toggle_row(
        Some('\u{E72E}'),
        "画面共有・録画に字幕を映さない",
        "オンにすると、相手の画面や録画には字幕が映りません。記録するときは、会議の参加者に伝えて同意を取ってください。",
        Tog::Capture,
        s.hide_from_capture,
    );
}

/// APIキーのカード（Soniox / OpenRouter 共通）
fn key_card(l: &mut Lay, title: &str, desc: &str, status: Option<(String, &str, bool)>, ed: Ed, save: Btn, delete: Btn, issue: Btn) {
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let right = CX + CW - CARD_PAD;
    // 状態のバッジ（右上）
    let bw = match &status {
        Some((tail, src, _)) => l.badge(right, y0 - 1.0, OK, &format!("設定済み …{tail}{src}")),
        None => l.badge(right, y0 - 1.0, WARN, "未設定"),
    };
    let bottom = l.card_head(y0, Some('\u{E192}'), title, desc, bw + 12.0);
    let iy = bottom + 12.0;
    let btn_w = text_w(l.st, Fnt::Body, "保存") + 32.0;
    let del_w = if status.as_ref().is_some_and(|s| s.2) { text_w(l.st, Fnt::Body, "削除") + 32.0 + 8.0 } else { 0.0 };
    let ix = CX + CARD_PAD + 32.0;
    let iw = right - ix - btn_w - 8.0 - del_w;
    l.input(R::new(ix, iy, iw, 32.0), ed);
    l.button(ix + iw + 8.0, iy, "保存", save, BtnStyle::Accent);
    if del_w > 0.0 {
        l.button(ix + iw + 8.0 + btn_w + 8.0, iy, "削除", delete, BtnStyle::Normal);
    }
    let ly = iy + 40.0;
    l.button(ix, ly, "キーを発行する ↗", issue, BtnStyle::Link);
    l.end_card(c, ly + 28.0 + CARD_PAD - 8.0);
}

fn page_soniox(l: &mut Lay) {
    let status = secret::key_status().map(|(tail, src)| {
        let (label, deletable) = match src {
            KeySource::Env => ("（環境変数）", false),
            KeySource::Saved => ("", true),
        };
        (tail, label, deletable)
    });
    key_card(
        l,
        "Soniox の APIキー",
        "Soniox Console で発行したキー。暗号化して保存します。",
        status,
        Ed::SxKey,
        Btn::SxSave,
        Btn::SxDelete,
        Btn::SonioxConsole,
    );

    l.section("音声の入力");
    // マイク
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let dw = 280.0;
    let bottom = l.card_head(y0, Some('\u{E720}'), "マイク", "自分の声を拾うデバイスです。変更は次の記録から効きます。", dw + 12.0);
    let h = bottom + CARD_PAD - l.y;
    let label = mic_label(l.st);
    l.out.push(Elem::Dropdown { r: R::new(CX + CW - CARD_PAD - dw, l.y + h / 2.0 - 16.0, dw, 32.0), label, dd: Dd::Mic });
    l.end_card(c, l.y + h);
    // PC の音（変えられない。仕組みの説明）
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let bottom = l.card_head(y0, Some('\u{E7F5}'), "PC の音", "Windows の既定の再生デバイスから、相手の声（PC から出ている音）を取り込みます。", 170.0);
    l.text(R::new(CX + CW - CARD_PAD - 160.0, y0, 160.0, 22.0), "既定の再生デバイス", Fnt::Body, FG2, RIGHT);
    l.end_card(c, bottom + CARD_PAD);

    let s = &l.st.s;
    let on = s.filler_removal;
    l.toggle_row(Some('\u{E8BD}'), "相槌だけの発言を消す", "「はい。」「ええ、ええ。」のような発言を、字幕と書き出しから消します。", Tog::Fillers, on);
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let bw = text_w(l.st, Fnt::Body, "編集…") + 32.0;
    let list: Vec<&str> = s.fillers.iter().map(|f| f.as_str()).collect();
    let preview: String = {
        let all = list.join("、");
        if all.chars().count() > 34 { format!("{}…", all.chars().take(34).collect::<String>()) } else { all }
    };
    let desc = if list.is_empty() { "まだありません".to_string() } else { format!("{} 語: {preview}", list.len()) };
    let bottom = l.card_head(y0, Some('\u{E8FD}'), "消す相槌", &desc, bw + 12.0);
    let h = bottom + CARD_PAD - l.y;
    l.button(CX + CW - CARD_PAD - bw, l.y + h / 2.0 - 16.0, "編集…", Btn::FillersEdit, BtnStyle::Normal);
    l.end_card(c, l.y + h);
}

fn mic_label(st: &St) -> String {
    let id = &st.s.mic_device_id;
    if id.is_empty() {
        return "既定のマイク".into();
    }
    st.mics.iter().find(|(i, _)| i == id).map(|(_, n)| n.clone()).unwrap_or_else(|| "（見つからないマイク）".into())
}

fn page_summary(l: &mut Lay) {
    let st = l.st;
    let s = &st.s;
    l.toggle_row(
        Some('\u{E8FD}'),
        "トピック要約",
        &format!("記録中、{} 分ごとに直近 10 分の書き起こしを要約し、字幕の上に出します。", s.summary_interval_min.max(1)),
        Tog::Summary,
        s.summary_enabled,
    );
    // 送信先の注意
    let note = "オンにすると、書き起こしの本文が OpenRouter を経由して、下で選んだモデルの提供元に送られます。社外秘の会議では送ってよいか確認してください。";
    let th = text_h(l.st, Fnt::Small, note, CW - CARD_PAD * 2.0 - 32.0);
    let top = l.y;
    let h = th + CARD_PAD * 2.0 - 4.0;
    l.out.push(Elem::Round { r: R::new(CX, top, CW, h), rad: 8.0, c: rgb(44, 38, 26), border: Some(rgb(92, 74, 40)) });
    l.text(R::new(CX + CARD_PAD, top + CARD_PAD - 3.0, 20.0, 18.0), '\u{E7BA}'.to_string(), Fnt::IconSmall, WARN, LEFT);
    l.text(R::new(CX + CARD_PAD + 28.0, top + CARD_PAD - 2.0, CW - CARD_PAD * 2.0 - 32.0, th + 2.0), note, Fnt::Small, rgb(236, 216, 176), WRAP);
    l.y += h + GAP;

    l.section("OpenRouter");
    let status = openrouter::key_status().map(|(tail, env)| (tail, if env { "（環境変数）" } else { "" }, !env));
    key_card(l, "OpenRouter の APIキー", "要約に使うキー。暗号化して保存します。", status, Ed::OrKey, Btn::OrSave, Btn::OrDelete, Btn::OpenRouterKeys);
    // モデル
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let iw = 300.0;
    let bottom = l.card_head(y0, Some('\u{E950}'), "モデル", "OpenRouter のモデル ID（Enter で保存）", iw + 12.0);
    let h = bottom + CARD_PAD - l.y;
    l.input(R::new(CX + CW - CARD_PAD - iw, l.y + h / 2.0 - 16.0, iw, 32.0), Ed::OrModel);
    l.end_card(c, l.y + h);
}

/// プロンプトの編集画面で保存・既定に戻したとき
fn prompt_saved() {
    toast("議事録のプロンプトを保存しました", true);
}

/// 消す相槌を保存したとき（settings.json は編集画面が書き換えている）
fn fillers_saved() {
    with_st(|st| st.s = config::load());
    relayout();
    toast("消す相槌を保存しました", true);
}

fn page_minutes(l: &mut Lay) {
    let st = l.st;
    let s = &st.s;
    let right = CX + CW - CARD_PAD;
    let ix = CX + CARD_PAD + 32.0;
    l.toggle_row(
        Some('\u{E8A5}'),
        "議事録を自動で作る",
        "記録を止めて保存したあと、文字起こし全体を AI に渡して議事録を作り、できたら通知します。",
        Tog::Minutes,
        s.minutes_enabled,
    );
    // 送信先の注意とキーの状態
    let key = match openrouter::key_status() {
        Some(_) => "APIキーは「トピック要約」で設定したものを使います。",
        None => "OpenRouter の APIキーが未設定です。「トピック要約」で入れてください。",
    };
    let note = format!("オンにすると、文字起こしの全文が OpenRouter を経由してモデルの提供元に送られます。{key}");
    let th = text_h(l.st, Fnt::Small, &note, CW - CARD_PAD * 2.0 - 32.0);
    let top = l.y;
    let h = th + CARD_PAD * 2.0 - 4.0;
    l.out.push(Elem::Round { r: R::new(CX, top, CW, h), rad: 8.0, c: rgb(44, 38, 26), border: Some(rgb(92, 74, 40)) });
    l.text(R::new(CX + CARD_PAD, top + CARD_PAD - 3.0, 20.0, 18.0), '\u{E7BA}'.to_string(), Fnt::IconSmall, WARN, LEFT);
    l.text(R::new(CX + CARD_PAD + 28.0, top + CARD_PAD - 2.0, CW - CARD_PAD * 2.0 - 32.0, th + 2.0), note, Fnt::Small, rgb(236, 216, 176), WRAP);
    l.y += h + GAP;

    // プロンプト
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let bw = text_w(l.st, Fnt::Body, "編集…") + 32.0;
    let desc = if minutes::is_customized(s) { "編集済みのプロンプトを使います。" } else { "既定のプロンプトを使います。" };
    let bottom = l.card_head(y0, Some('\u{E70F}'), "プロンプト", &format!("議事録の作り方の指示です。{desc}"), bw + 12.0);
    let h = bottom + CARD_PAD - l.y;
    l.button(right - bw, l.y + h / 2.0 - 16.0, "編集…", Btn::PromptEdit, BtnStyle::Normal);
    l.end_card(c, l.y + h);

    // 保存先
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let bottom = l.card_head(y0, Some('\u{E8B7}'), "議事録の保存先", "空なら文字起こしと同じフォルダに「<ファイル名> 議事録.md」で保存します。", 0.0);
    let iy = bottom + 12.0;
    let b1 = text_w(l.st, Fnt::Body, "参照…") + 32.0;
    let b2 = text_w(l.st, Fnt::Body, "開く") + 32.0;
    let iw = right - ix - b1 - b2 - 16.0;
    l.input(R::new(ix, iy, iw, 32.0), Ed::MinDir);
    l.button(ix + iw + 8.0, iy, "参照…", Btn::MinBrowse, BtnStyle::Normal);
    l.button(ix + iw + 16.0 + b1, iy, "開く", Btn::MinOpen, BtnStyle::Normal);
    let mut end = iy + 32.0;
    if !s.minutes_dir.trim().is_empty() {
        l.button(ix, iy + 40.0, "既定に戻す", Btn::MinReset, BtnStyle::Link);
        end = iy + 40.0 + 24.0;
    }
    l.end_card(c, end + CARD_PAD);

    // モデル
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let iw = 300.0;
    let bottom = l.card_head(y0, Some('\u{E950}'), "モデル", "OpenRouter のモデル ID（Enter で保存）", iw + 12.0);
    let h = bottom + CARD_PAD - l.y;
    l.input(R::new(CX + CW - CARD_PAD - iw, l.y + h / 2.0 - 16.0, iw, 32.0), Ed::MinModel);
    l.end_card(c, l.y + h);
}

fn page_files(l: &mut Lay) {
    let st = l.st;
    let s = &st.s;
    let right = CX + CW - CARD_PAD;
    let ix = CX + CARD_PAD + 32.0;

    // 保存先
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let bottom = l.card_head(y0, Some('\u{E8B7}'), "文字起こしの保存先", "Markdown の書き出し先フォルダです。空にすると既定の場所を使います。", 0.0);
    let iy = bottom + 12.0;
    let b1 = text_w(l.st, Fnt::Body, "参照…") + 32.0;
    let b2 = text_w(l.st, Fnt::Body, "開く") + 32.0;
    let iw = right - ix - b1 - b2 - 16.0;
    l.input(R::new(ix, iy, iw, 32.0), Ed::OutDir);
    l.button(ix + iw + 8.0, iy, "参照…", Btn::OutBrowse, BtnStyle::Normal);
    l.button(ix + iw + 16.0 + b1, iy, "開く", Btn::OutOpen, BtnStyle::Normal);
    let ly = iy + 40.0;
    let mut end = iy + 32.0;
    if !s.output_dir.trim().is_empty() {
        l.button(ix, ly, "既定に戻す", Btn::OutReset, BtnStyle::Link);
        end = ly + 24.0;
    }
    l.end_card(c, end + CARD_PAD);

    // 辞書
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let bottom = l.card_head(
        y0,
        Some('\u{E82D}'),
        "辞書ファイル",
        "用語は Soniox に送って認識を助け、置き換えは字幕と書き出しに使います。Dropbox などの同期フォルダに置くと、複数の PC で共有できます。",
        0.0,
    );
    let iy = bottom + 12.0;
    let iw = right - ix - b1 - 8.0;
    l.input(R::new(ix, iy, iw, 32.0), Ed::DictPath);
    l.button(ix + iw + 8.0, iy, "参照…", Btn::DictBrowse, BtnStyle::Normal);
    let ly = iy + 40.0;
    let (c_dot, stat) = dict_stats(&s.dictionary_path());
    l.out.push(Elem::Dot { r: R::new(ix + 1.0, ly + 8.0, 8.0, 8.0), c: c_dot });
    l.text(R::new(ix + 16.0, ly, iw - 120.0, 24.0), stat, Fnt::Small, FG2, LEFT);
    if !s.dictionary_path.trim().is_empty() {
        let w = text_w(l.st, Fnt::Body, "既定に戻す") + 4.0;
        l.button(right - w, ly - 4.0, "既定に戻す", Btn::DictReset, BtnStyle::Link);
    }
    l.end_card(c, ly + 24.0 + CARD_PAD);

    l.toggle_row(Some('\u{E8EC}'), "辞書を使う", "オフにすると、用語も置き換えも使いません。変更は次の記録から効きます。", Tog::UseDict, s.use_dictionary);
}

/// タグ別ページの 1 行（左にアイコンと名前、右に操作）。操作を置く範囲 (x, y, w) を返す
fn tag_row(l: &mut Lay, icon: char, title: &str) -> (f32, f32, f32) {
    let c = l.begin_card();
    let h = 50.0;
    let y = l.y;
    l.text(R::new(CX + CARD_PAD, y, 20.0, h), icon.to_string(), Fnt::Icon, FG2, LEFT);
    l.text(R::new(CX + CARD_PAD + 32.0, y, 150.0, h), title, Fnt::BodyStrong, FG, LEFT);
    let x = CX + CARD_PAD + 182.0;
    l.end_card(c, y + h);
    (x, y + (h - 32.0) / 2.0, CX + CW - CARD_PAD - x)
}

fn tri_label(v: Option<bool>, base: bool) -> String {
    match v {
        None => format!("既定（{}）", if base { "オン" } else { "オフ" }),
        Some(true) => "オン".into(),
        Some(false) => "オフ".into(),
    }
}

fn page_tags(l: &mut Lay) {
    let st = l.st;
    let s = &st.s;
    let Some(tag) = st.tag_sel.clone() else {
        let c = l.begin_card();
        let y0 = l.y + CARD_PAD;
        let bottom = l.card_head(y0, Some('\u{E8EC}'), "タグがまだありません", "記録を始めるとタグを付けられます。付けたタグごとに、ここで設定を変えられます。", 0.0);
        l.end_card(c, bottom + CARD_PAD);
        return;
    };
    let p = s.profile(&tag).cloned().unwrap_or_default();

    // タグの選択
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let dw = 280.0;
    let n = s.tag_profiles.iter().filter(|p| !p.is_empty()).count();
    let bottom = l.card_head(y0, Some('\u{E8EC}'), "設定するタグ", &format!("タグ別の設定があるタグ: {n} 件"), dw + 12.0);
    let h = bottom + CARD_PAD - l.y;
    let label = if s.profile(&tag).is_some() { format!("{tag}（設定あり）") } else { tag.clone() };
    l.out.push(Elem::Dropdown { r: R::new(CX + CW - CARD_PAD - dw, l.y + h / 2.0 - 16.0, dw, 32.0), label, dd: Dd::Tag });
    l.end_card(c, l.y + h);

    let b_ref = text_w(l.st, Fnt::Body, "参照…") + 32.0;
    // 入力欄 + 参照（+ 編集）
    let path_row = |l: &mut Lay, icon: char, title: &str, ed: Ed, browse: Btn, edit: Option<Btn>| {
        let (x, y, w) = tag_row(l, icon, title);
        let b_edit = if edit.is_some() { text_w(l.st, Fnt::Body, "編集…") + 32.0 + 6.0 } else { 0.0 };
        let iw = w - b_ref - 6.0 - b_edit;
        l.input(R::new(x, y, iw, 32.0), ed);
        l.button(x + iw + 6.0, y, "参照…", browse, BtnStyle::Normal);
        if let Some(b) = edit {
            l.button(x + iw + 6.0 + b_ref + 6.0, y, "編集…", b, BtnStyle::Normal);
        }
    };
    path_row(l, '\u{E8B7}', "文字起こしの保存先", Ed::TagOutDir, Btn::TagOutBrowse, None);
    path_row(l, '\u{E82D}', "辞書ファイル", Ed::TagDictPath, Btn::TagDictBrowse, None);
    path_row(l, '\u{E70F}', "議事録のプロンプト", Ed::TagPrompt, Btn::TagPromptBrowse, Some(Btn::TagPromptEdit));
    path_row(l, '\u{E8A5}', "議事録の保存先", Ed::TagMinDir, Btn::TagMinBrowse, None);

    // 既定 / オン / オフ
    for (icon, title, dd, v, base) in [
        ('\u{E8A5}', "議事録を自動で作る", Dd::TagMinutes, p.minutes_enabled, s.minutes_enabled),
        ('\u{E8FD}', "トピック要約", Dd::TagSummary, p.summary_enabled, s.summary_enabled),
        ('\u{E8EC}', "辞書を使う", Dd::TagUseDict, p.use_dictionary, s.use_dictionary),
    ] {
        let (x, y, w) = tag_row(l, icon, title);
        let dw = 180.0_f32.min(w);
        l.out.push(Elem::Dropdown { r: R::new(x + w - dw, y, dw, 32.0), label: tri_label(v, base), dd });
    }
}

/// 選んでいるタグを変え、タグ別の入力欄にその値を入れる（None なら今の選択か、最初のタグ）
fn select_tag(tag: Option<String>) {
    let Some((edits, s, cur)) = with_st(|st| (st.edits, st.s.clone(), st.tag_sel.clone())) else { return };
    let mut tags = s.tags.clone();
    for p in &s.tag_profiles {
        if !tags.contains(&p.tag) {
            tags.push(p.tag.clone());
        }
    }
    tags.sort();
    let sel = tag.or(cur).filter(|t| tags.contains(t)).or_else(|| {
        // いま記録しているタグがあれば、それを最初に出す
        config::active_tag().filter(|t| tags.contains(t)).or_else(|| tags.first().cloned())
    });
    let p = sel.as_deref().and_then(|t| s.profile(t)).cloned().unwrap_or_default();
    let vals = [
        (Ed::TagOutDir, p.output_dir.unwrap_or_default()),
        (Ed::TagDictPath, p.dictionary_path.unwrap_or_default()),
        (Ed::TagPrompt, p.minutes_prompt_path.unwrap_or_default()),
        (Ed::TagMinDir, p.minutes_dir.unwrap_or_default()),
    ];
    for (e, v) in &vals {
        unsafe { set_edit_text(edits[*e as usize], v) };
    }
    with_st(|st| {
        st.tag_sel = sel;
        for (e, v) in vals {
            st.edit_saved[e as usize] = v;
        }
    });
}

fn dropdown_rect(st: &St, dd: Dd) -> Option<R> {
    st.elems.iter().find_map(|e| match e {
        Elem::Dropdown { r, dd: d, .. } if *d == dd => Some(*r),
        _ => None,
    })
}

/// ドロップダウンの下にメニューを出して、選んだ項目の番号を返す
fn popup_below(hwnd: HWND, rect: Option<R>, items: &[(String, bool)]) -> Option<usize> {
    let k = with_st(|st| st.k).unwrap_or(1.0);
    unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        for (i, (name, checked)) in items.iter().enumerate() {
            let t = wide(name);
            let flags = if *checked { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, i + 1, PCWSTR(t.as_ptr()));
        }
        let r = rect.unwrap_or(R::new(CX, 200.0, 200.0, 32.0));
        let mut pt = POINT { x: (r.x * k) as i32, y: ((r.y + r.h + 4.0) * k) as i32 };
        let _ = ClientToScreen(hwnd, &mut pt);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTBUTTON, pt.x, pt.y, None, hwnd, None).0 as usize;
        let _ = DestroyMenu(menu);
        if cmd == 0 { None } else { Some(cmd - 1) }
    }
}

/// タグ別ページのドロップダウン（タグの選択 / 既定・オン・オフ）
fn pick_tag_option(hwnd: HWND, dd: Dd) {
    // 入力中の欄を先に保存する
    unsafe {
        let _ = SetFocus(Some(hwnd));
    }
    let Some((s, sel, rect)) = with_st(|st| (st.s.clone(), st.tag_sel.clone(), dropdown_rect(st, dd))) else { return };
    if dd == Dd::Tag {
        let mut tags = s.tags.clone();
        for p in &s.tag_profiles {
            if !tags.contains(&p.tag) {
                tags.push(p.tag.clone());
            }
        }
        tags.sort();
        let items: Vec<(String, bool)> = tags
            .iter()
            .map(|t| (if s.profile(t).is_some() { format!("{t}（設定あり）") } else { t.clone() }, sel.as_deref() == Some(t.as_str())))
            .collect();
        if let Some(i) = popup_below(hwnd, rect, &items) {
            select_tag(Some(tags[i].clone()));
            relayout();
        }
        return;
    }
    let Some(tag) = sel else { return };
    let p = s.profile(&tag).cloned().unwrap_or_default();
    let (cur, base, what) = match dd {
        Dd::TagMinutes => (p.minutes_enabled, s.minutes_enabled, "議事録の自動作成"),
        Dd::TagSummary => (p.summary_enabled, s.summary_enabled, "トピック要約"),
        _ => (p.use_dictionary, s.use_dictionary, "辞書"),
    };
    let choices = [None, Some(true), Some(false)];
    let items: Vec<(String, bool)> = choices.iter().map(|c| (tri_label(*c, base), *c == cur)).collect();
    let Some(i) = popup_below(hwnd, rect, &items) else { return };
    let v = choices[i];
    update_settings(|s| {
        s.edit_profile(&tag, |p: &mut TagProfile| match dd {
            Dd::TagMinutes => p.minutes_enabled = v,
            Dd::TagSummary => p.summary_enabled = v,
            _ => p.use_dictionary = v,
        })
    });
    toast(format!("「{tag}」の{what}を「{}」にしました", tri_label(v, base)), true);
    relayout();
}

/// タグのプロンプトを編集する。まだ無ければ、いまの既定のプロンプトを写してタグ用のファイルを作る
fn edit_tag_prompt(hwnd: HWND) {
    unsafe {
        let _ = SetFocus(Some(hwnd));
    }
    let Some(tag) = with_st(|st| st.tag_sel.clone()).flatten() else { return };
    let s = config::load();
    let path = match s.profile(&tag).and_then(|p| p.minutes_prompt_path.clone()).filter(|v| !v.trim().is_empty()) {
        Some(p) => PathBuf::from(p),
        None => {
            let path = minutes::tag_prompt_path(&tag);
            if !path.exists() {
                let base = minutes::load_prompt_at(&minutes::prompt_path_for(&s));
                if let Err(e) = minutes::save_prompt_at(&path, &base) {
                    toast(e, false);
                    return;
                }
            }
            let v = path.display().to_string();
            update_settings(|s| s.edit_profile(&tag, |p| p.minutes_prompt_path = Some(v.clone())));
            select_tag(Some(tag.clone()));
            toast(format!("「{tag}」用のプロンプトを作りました"), true);
            path
        }
    };
    prompt_editor::open(hwnd, prompt_editor::Kind::Minutes, path, &format!("タグ: {tag}"), prompt_saved);
    relayout();
}

fn dict_stats(p: &Path) -> (COLORREF, String) {
    match std::fs::read_to_string(p) {
        Ok(t) => match dict_file::parse(&t) {
            Ok(d) => (OK, format!("用語 {} 件・置き換え {} 件", d.terms.len(), d.replacements.len())),
            Err(_) => (DANGER, "読めません（JSON の形式を確認してください）".into()),
        },
        Err(_) => (FG3, "まだありません（右クリック →「辞書に用語を追加」で作られます）".into()),
    }
}

fn page_about(l: &mut Lay) {
    // アプリ
    let c = l.begin_card();
    let y = l.y + CARD_PAD + 2.0;
    l.out.push(Elem::Round { r: R::new(CX + CARD_PAD, y, 48.0, 48.0), rad: 12.0, c: ACCENT, border: None });
    l.text(R::new(CX + CARD_PAD, y, 48.0, 48.0), '\u{E8C1}'.to_string(), Fnt::IconBig, ON_ACCENT, CENTER);
    let tx = CX + CARD_PAD + 64.0;
    l.text(R::new(tx, y - 2.0, CW - 100.0, 28.0), "Live Caption", Fnt::Big, FG, LEFT);
    l.text(R::new(tx, y + 28.0, CW - 100.0, 20.0), format!("バージョン {}", env!("CARGO_PKG_VERSION")), Fnt::Small, FG2, LEFT);
    let note = "会議の音声（マイクと PC の音）を Soniox で文字起こしして、字幕と Markdown に書き出す非公式アプリです。Soniox 社とは関係ありません。";
    let th = text_h(l.st, Fnt::Small, note, CW - CARD_PAD * 2.0);
    l.text(R::new(CX + CARD_PAD, y + 62.0, CW - CARD_PAD * 2.0, th + 2.0), note, Fnt::Small, FG2, WRAP);
    l.end_card(c, y + 62.0 + th + CARD_PAD);

    l.section("外部に送るデータ");
    let sum_on = l.st.s.summary_enabled;
    for (icon, title, desc, on) in [
        ('\u{E720}', "Soniox", "マイクと PC の音を混ぜた音声と、辞書の用語。記録中ずっと送ります。", true),
        ('\u{E8FD}', "OpenRouter", "トピック要約がオンなら直近の書き起こしを 5 分ごとに、議事録がオンなら記録の終了後に全文を送ります。", sum_on || l.st.s.minutes_enabled),
    ] {
        let c = l.begin_card();
        let y0 = l.y + CARD_PAD;
        let right = CX + CW - CARD_PAD;
        let bw = if on { l.badge(right, y0 - 1.0, OK, "送信する") } else { l.badge(right, y0 - 1.0, FG3, "送信しない") };
        let bottom = l.card_head(y0, Some(icon), title, desc, bw + 12.0);
        l.end_card(c, bottom + CARD_PAD);
    }

    l.section("フォルダ");
    let c = l.begin_card();
    let y0 = l.y + CARD_PAD;
    let right = CX + CW - CARD_PAD;
    let w2 = text_w(l.st, Fnt::Body, "ログを開く") + 32.0;
    let w1 = text_w(l.st, Fnt::Body, "設定フォルダを開く") + 32.0;
    let bottom = l.card_head(y0, Some('\u{E713}'), "設定とログ", "設定・暗号化した APIキー・エラーのログの置き場所", w1 + w2 + 20.0);
    let h = bottom + CARD_PAD - l.y;
    let by = l.y + h / 2.0 - 16.0;
    l.button(right - w2 - w1 - 8.0, by, "設定フォルダを開く", Btn::OpenAppDir, BtnStyle::Normal);
    l.button(right - w2, by, "ログを開く", Btn::OpenLog, BtnStyle::Normal);
    l.end_card(c, l.y + h);
}

// ============================================================================
// 描画
// ============================================================================

fn argb(c: COLORREF, a: u8) -> u32 {
    let v = c.0;
    let (r, g, b) = (v & 0xFF, (v >> 8) & 0xFF, (v >> 16) & 0xFF);
    (a as u32) << 24 | r << 16 | g << 8 | b
}

struct Gp(*mut GpGraphics);

impl Gp {
    unsafe fn new(hdc: HDC) -> Gp {
        let mut g = std::ptr::null_mut();
        GdipCreateFromHDC(hdc, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        Gp(g)
    }

    unsafe fn path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
        let mut p = std::ptr::null_mut();
        GdipCreatePath(FillModeAlternate, &mut p);
        let r = r.min(w / 2.0).min(h / 2.0);
        let d = r * 2.0;
        if d <= 0.0 {
            GdipAddPathRectangle(p, x, y, w, h);
        } else {
            GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
            GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
            GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(p);
        }
        p
    }

    unsafe fn round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: u32, border: Option<(u32, f32)>) {
        let p = Self::path(x, y, w, h, r);
        let mut br = std::ptr::null_mut();
        GdipCreateSolidFill(fill, &mut br);
        GdipFillPath(self.0, br as *mut GpBrush, p);
        GdipDeleteBrush(br as *mut GpBrush);
        if let Some((c, bw)) = border {
            let mut pen = std::ptr::null_mut();
            GdipCreatePen1(c, bw, UnitPixel, &mut pen);
            GdipDrawPath(self.0, pen, p);
            GdipDeletePen(pen);
        }
        GdipDeletePath(p);
    }

    unsafe fn ellipse(&self, x: f32, y: f32, w: f32, h: f32, fill: u32) {
        let mut br = std::ptr::null_mut();
        GdipCreateSolidFill(fill, &mut br);
        GdipFillEllipse(self.0, br as *mut GpBrush, x, y, w, h);
        GdipDeleteBrush(br as *mut GpBrush);
    }
}

impl Drop for Gp {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteGraphics(self.0);
        }
    }
}

unsafe fn draw_text(hdc: HDC, st: &St, r: R, s: &str, f: Fnt, c: COLORREF, flags: DRAW_TEXT_FORMAT) {
    let k = st.k;
    let old = SelectObject(hdc, st.fonts.get(f).into());
    SetTextColor(hdc, c);
    let mut t: Vec<u16> = s.encode_utf16().collect();
    let mut rc = RECT { left: (r.x * k).round() as i32, top: (r.y * k).round() as i32, right: ((r.x + r.w) * k).round() as i32, bottom: ((r.y + r.h) * k).round() as i32 };
    DrawTextW(hdc, &mut t, &mut rc, flags);
    SelectObject(hdc, old);
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut cr = RECT::default();
    let _ = GetClientRect(hwnd, &mut cr);
    let (w, h) = (cr.right, cr.bottom);
    let mem = CreateCompatibleDC(Some(hdc));
    let bmp = CreateCompatibleBitmap(hdc, w.max(1), h.max(1));
    let old_bmp = SelectObject(mem, bmp.into());
    SetBkMode(mem, TRANSPARENT);
    let focus = GetFocus();
    with_st(|st| {
        let k = st.k;
        let s = |v: f32| v * k;
        let gp = Gp::new(mem);
        for e in &st.elems {
            match e {
                Elem::Fill { r, c } => {
                    let br = CreateSolidBrush(*c);
                    let rc = RECT { left: s(r.x) as i32, top: s(r.y) as i32, right: s(r.x + r.w).ceil() as i32, bottom: s(r.y + r.h).ceil() as i32 };
                    FillRect(mem, &rc, br);
                    let _ = DeleteObject(br.into());
                }
                Elem::Round { r, rad, c, border } => {
                    gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(*rad), argb(*c, 255), border.map(|b| (argb(b, 255), k)));
                }
                Elem::Card { r, act } => {
                    let hot = act.is_some() && st.hover == *act;
                    gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(8.0), argb(if hot { CARD_HOVER } else { CARD }, 255), Some((argb(CARD_BORDER, 255), k)));
                }
                Elem::Text { r, s: t, f, c, flags } => draw_text(mem, st, *r, t, *f, *c, *flags),
                Elem::Nav { r, i } => {
                    let sel = st.page as usize == *i;
                    let hot = st.hover == Some(Act::Nav(*i));
                    if sel || hot {
                        gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(6.0), argb(if sel { NAV_SEL } else { NAV_HOVER }, 255), None);
                    }
                    if sel {
                        gp.round(s(r.x), s(r.y + 11.0), s(3.0), s(r.h - 22.0), s(1.5), argb(ACCENT, 255), None);
                    }
                    let (_, name, icon) = PAGES[*i];
                    let c = if sel { FG } else { FG2 };
                    draw_text(mem, st, R::new(r.x + 16.0, r.y, 20.0, r.h), &icon.to_string(), Fnt::Icon, if sel { ACCENT } else { FG2 }, LEFT);
                    draw_text(mem, st, R::new(r.x + 46.0, r.y, r.w - 52.0, r.h), name, if sel { Fnt::BodyStrong } else { Fnt::Body }, c, LEFT);
                }
                Elem::Toggle { r, t, on } => {
                    let hot = st.hover == Some(Act::Toggle(*t));
                    let (bg, knob) = if *on { (if hot { ACCENT_HOVER } else { ACCENT }, ON_ACCENT) } else { (BG, if hot { FG } else { FG2 }) };
                    let border = if *on { None } else { Some((argb(if hot { FG2 } else { TOGGLE_OFF }, 255), k)) };
                    gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(r.h / 2.0), argb(bg, 255), border);
                    let d = r.h - 8.0;
                    let kx = if *on { r.x + r.w - 4.0 - d } else { r.x + 4.0 };
                    gp.ellipse(s(kx), s(r.y + 4.0), s(d), s(d), argb(knob, 255));
                }
                Elem::Slider { r, s: sl, min, max, v } => {
                    let t = ((*v - *min) as f32 / (*max - *min).max(1) as f32).clamp(0.0, 1.0);
                    let hot = st.hover == Some(Act::Slider(*sl)) || st.drag == Some(*sl);
                    gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(2.0), argb(TOGGLE_OFF, 255), None);
                    gp.round(s(r.x), s(r.y), s(r.w * t), s(r.h), s(2.0), argb(ACCENT, 255), None);
                    let cx = r.x + r.w * t;
                    let cy = r.y + r.h / 2.0;
                    gp.ellipse(s(cx - 10.0), s(cy - 10.0), s(20.0), s(20.0), argb(rgb(58, 61, 72), 255));
                    let inner = if hot { 12.0 } else { 9.0 };
                    gp.ellipse(s(cx - inner / 2.0), s(cy - inner / 2.0), s(inner), s(inner), argb(ACCENT, 255));
                }
                Elem::Button { r, b, label, style } => {
                    let hot = st.hover == Some(Act::Button(*b));
                    match style {
                        BtnStyle::Accent => {
                            gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(6.0), argb(if hot { ACCENT_HOVER } else { ACCENT }, 255), None);
                            draw_text(mem, st, *r, label, Fnt::BodyStrong, ON_ACCENT, CENTER);
                        }
                        BtnStyle::Normal => {
                            gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(6.0), argb(if hot { BTN_HOVER } else { BTN }, 255), Some((argb(rgb(64, 67, 80), 255), k)));
                            draw_text(mem, st, *r, label, Fnt::Body, FG, CENTER);
                        }
                        BtnStyle::Link => {
                            draw_text(mem, st, R::new(r.x, r.y, r.w, 24.0), label, Fnt::Body, if hot { ACCENT_HOVER } else { ACCENT }, LEFT);
                        }
                    }
                }
                Elem::Dropdown { r, label, dd } => {
                    let hot = st.hover == Some(Act::Drop(*dd));
                    gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(6.0), argb(if hot { BTN_HOVER } else { BTN }, 255), Some((argb(rgb(64, 67, 80), 255), k)));
                    draw_text(mem, st, R::new(r.x + 12.0, r.y, r.w - 40.0, r.h), label, Fnt::Body, FG, LEFT);
                    draw_text(mem, st, R::new(r.x + r.w - 30.0, r.y, 20.0, r.h), "\u{E70D}", Fnt::IconSmall, FG2, CENTER);
                }
                Elem::Input { r, e } => {
                    let focused = st.edits[*e as usize] == focus;
                    let bc = if focused { ACCENT } else { INPUT_BORDER };
                    gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(6.0), argb(INPUT_BG, 255), Some((argb(bc, 255), if focused { 2.0 * k } else { k })));
                }
                Elem::Dot { r, c } => gp.ellipse(s(r.x), s(r.y), s(r.w), s(r.h), argb(*c, 255)),
                Elem::Preview { r } => paint_preview(mem, st, &gp, *r),
            }
        }
    });
    let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
    SelectObject(mem, old_bmp);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem);
    let _ = EndPaint(hwnd, &ps);
}

/// 「表示」のプレビュー。それっぽい背景の上に、いまの濃さ・文字サイズで字幕を重ねる
unsafe fn paint_preview(hdc: HDC, st: &St, gp: &Gp, r: R) {
    let k = st.k;
    let s = |v: f32| v * k;
    // 背景（後ろのアプリのつもり。透け具合が分かるよう、色の帯を斜めに）
    gp.round(s(r.x), s(r.y), s(r.w), s(r.h), s(8.0), argb(rgb(58, 92, 140), 255), Some((argb(CARD_BORDER, 255), k)));
    let save = SaveDC(hdc);
    let rgn = CreateRoundRectRgn(s(r.x) as i32, s(r.y) as i32, s(r.x + r.w) as i32 + 1, s(r.y + r.h) as i32 + 1, s(16.0) as i32, s(16.0) as i32);
    SelectClipRgn(hdc, Some(rgn));
    for (i, c) in [rgb(212, 132, 92), rgb(236, 206, 120), rgb(110, 176, 140)].iter().enumerate() {
        let x0 = r.x + 60.0 + i as f32 * 150.0;
        let mut p = std::ptr::null_mut();
        GdipCreatePath(FillModeAlternate, &mut p);
        let pts = [
            PointF { X: s(x0), Y: s(r.y) },
            PointF { X: s(x0 + 90.0), Y: s(r.y) },
            PointF { X: s(x0 + 30.0), Y: s(r.y + r.h) },
            PointF { X: s(x0 - 60.0), Y: s(r.y + r.h) },
        ];
        GdipAddPathPolygon(p, pts.as_ptr(), pts.len() as i32);
        let mut br = std::ptr::null_mut();
        GdipCreateSolidFill(argb(*c, 255), &mut br);
        GdipFillPath(gp.0, br as *mut GpBrush, p);
        GdipDeleteBrush(br as *mut GpBrush);
        GdipDeletePath(p);
    }
    // 字幕
    let alpha = st.s.opacity.max(60);
    let (bx, by, bw, bh) = (r.x + 24.0, r.y + 16.0, r.w - 48.0, r.h - 32.0);
    gp.round(s(bx), s(by), s(bw), s(bh), s(10.0), argb(PREVIEW_BG, alpha), Some((argb(rgb(70, 72, 84), alpha), k)));
    let fs = st.s.font_size.clamp(FONT_MIN, FONT_MAX) as f32;
    let mk = |weight: i32| {
        CreateFontW(
            -(fs * k).round() as i32,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Yu Gothic UI"),
        )
    };
    let (f_label, f_text) = (mk(700), mk(400));
    let inner = CreateRectRgn(s(bx + 2.0) as i32, s(by + 2.0) as i32, s(bx + bw - 2.0) as i32, s(by + bh - 2.0) as i32);
    SelectClipRgn(hdc, Some(inner));
    let line_h = fs * 1.5;
    let mut y = by + 12.0;
    for (label, color, text) in [("話者1", SPEAKER1, "それでは、来週のリリース日程から確認します。"), ("話者2", SPEAKER2, "はい、QA は月曜から始められます。")] {
        let old = SelectObject(hdc, f_label.into());
        SetTextColor(hdc, color);
        let lt: Vec<u16> = label.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &lt, &mut sz);
        let _ = TextOutW(hdc, s(bx + 16.0) as i32, s(y) as i32, &lt);
        SelectObject(hdc, f_text.into());
        SetTextColor(hdc, FG);
        let tt: Vec<u16> = text.encode_utf16().collect();
        let _ = TextOutW(hdc, s(bx + 16.0) as i32 + sz.cx + s(10.0) as i32, s(y) as i32, &tt);
        SelectObject(hdc, old);
        y += line_h;
    }
    let _ = RestoreDC(hdc, save);
    let _ = DeleteObject(rgn.into());
    let _ = DeleteObject(inner.into());
    let _ = DeleteObject(f_label.into());
    let _ = DeleteObject(f_text.into());
    // 右下に「プレビュー」
    let tw = text_w(st, Fnt::Small, "プレビュー") + 20.0;
    gp.round(s(r.x + r.w - tw - 10.0), s(r.y + r.h - 30.0), s(tw), s(22.0), s(11.0), argb(rgb(20, 21, 26), 200), None);
    draw_text(hdc, st, R::new(r.x + r.w - tw - 10.0, r.y + r.h - 30.0, tw, 22.0), "プレビュー", Fnt::Small, FG2, CENTER);
}

// ============================================================================
// 入力
// ============================================================================

fn hit(x: f32, y: f32) -> Option<Act> {
    with_st(|st| st.elems.iter().rev().filter_map(|e| e.act()).find(|(r, _)| r.contains(x, y)).map(|(_, a)| a)).flatten()
}

fn mouse_pos(lp: LPARAM) -> (f32, f32) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    let k = with_st(|st| st.k).unwrap_or(1.0);
    (x / k, y / k)
}

fn slider_set(sld: Sld, x: f32) {
    let v = with_st(|st| {
        st.elems.iter().find_map(|e| match e {
            Elem::Slider { r, s, min, max, .. } if *s == sld => {
                let t = ((x - r.x) / r.w).clamp(0.0, 1.0);
                Some((*min as f32 + t * (*max - *min) as f32).round() as i32)
            }
            _ => None,
        })
    })
    .flatten();
    let Some(v) = v else { return };
    let applied = with_st(|st| {
        match sld {
            Sld::Font => {
                if st.s.font_size == v {
                    return None;
                }
                st.s.font_size = v;
            }
            Sld::Opacity => {
                let o = pct_to_opacity(v);
                if st.s.opacity == o {
                    return None;
                }
                st.s.opacity = o;
            }
        }
        Some((st.s.font_size, st.s.opacity))
    })
    .flatten();
    if let Some((f, o)) = applied {
        crate::ui::apply_appearance(f, o);
        relayout();
    }
}

fn toast(msg: impl Into<String>, ok: bool) {
    if let Some(h) = with_st(|st| {
        st.toast = Some((msg.into(), ok));
        st.hwnd
    }) {
        unsafe {
            SetTimer(Some(h), TIMER_TOAST, 2600, None);
        }
        relayout();
    }
}

/// 設定を読み直して 1 か所変えて保存し、字幕ウィンドウにも知らせる
fn update_settings(f: impl FnOnce(&mut Settings)) {
    let mut s = config::load();
    f(&mut s);
    config::save(&s);
    with_st(|st| st.s = s);
    crate::ui::settings_saved();
}

fn activate(a: Act) {
    let Some(hwnd) = with_st(|st| st.hwnd) else { return };
    match a {
        Act::Nav(i) => set_page(Page::from_index(i)),
        Act::Toggle(t) => {
            let on = with_st(|st| match t {
                Tog::Capture => !st.s.hide_from_capture,
                Tog::Summary => !st.s.summary_enabled,
                Tog::Minutes => !st.s.minutes_enabled,
                Tog::UseDict => !st.s.use_dictionary,
                Tog::Fillers => !st.s.filler_removal,
            })
            .unwrap_or(false);
            match t {
                Tog::Capture => {
                    crate::ui::set_capture_hidden(on);
                    with_st(|st| st.s.hide_from_capture = on);
                }
                Tog::Summary => update_settings(|s| s.summary_enabled = on),
                Tog::Minutes => update_settings(|s| s.minutes_enabled = on),
                Tog::UseDict => update_settings(|s| s.use_dictionary = on),
                Tog::Fillers => update_settings(|s| s.filler_removal = on),
            }
            let what = match t {
                Tog::Capture => "画面共有に映さない",
                Tog::Summary => "トピック要約",
                Tog::Minutes => "議事録の自動作成",
                Tog::UseDict => "辞書",
                Tog::Fillers => "相槌の削除",
            };
            toast(format!("{what}を{}にしました", if on { "オン" } else { "オフ" }), true);
        }
        Act::Slider(_) => {}
        Act::Drop(Dd::Mic) => pick_mic(hwnd),
        Act::Drop(dd) => pick_tag_option(hwnd, dd),
        Act::Button(b) => button(hwnd, b),
    }
}

unsafe fn open_shell(target: &str) {
    let t = wide(target);
    ShellExecuteW(None, w!("open"), PCWSTR(t.as_ptr()), None, None, SW_SHOWNORMAL);
}

fn button(hwnd: HWND, b: Btn) {
    unsafe {
        match b {
            Btn::SxSave | Btn::OrSave => save_key(if b == Btn::SxSave { Ed::SxKey } else { Ed::OrKey }),
            Btn::SxDelete => {
                secret::delete_key();
                toast("保存していた Soniox のキーを削除しました", true);
            }
            Btn::OrDelete => {
                openrouter::delete_key();
                crate::ui::settings_saved();
                toast("保存していた OpenRouter のキーを削除しました", true);
            }
            Btn::SonioxConsole => open_shell("https://console.soniox.com/"),
            Btn::OpenRouterKeys => open_shell("https://openrouter.ai/keys"),
            Btn::OutBrowse => {
                if let Some(p) = pick_path(hwnd, PickKind::Folder) {
                    set_path(Ed::OutDir, &p.display().to_string());
                }
            }
            Btn::OutOpen => {
                let d = config::load().output_dir();
                let _ = std::fs::create_dir_all(&d);
                open_shell(&d.display().to_string());
            }
            Btn::OutReset => set_path(Ed::OutDir, ""),
            Btn::DictBrowse => {
                if let Some(p) = pick_path(hwnd, PickKind::Dict) {
                    set_path(Ed::DictPath, &p.display().to_string());
                }
            }
            Btn::DictReset => set_path(Ed::DictPath, ""),
            Btn::PromptEdit => {
                let base = config::load();
                prompt_editor::open(hwnd, prompt_editor::Kind::Minutes, minutes::prompt_path_for(&base), "既定", prompt_saved);
            }
            Btn::FillersEdit => prompt_editor::open(hwnd, prompt_editor::Kind::Fillers, PathBuf::new(), "", fillers_saved),
            Btn::TagOutBrowse | Btn::TagMinBrowse => {
                if let Some(p) = pick_path(hwnd, PickKind::Folder) {
                    set_path(if b == Btn::TagOutBrowse { Ed::TagOutDir } else { Ed::TagMinDir }, &p.display().to_string());
                }
            }
            Btn::TagDictBrowse => {
                if let Some(p) = pick_path(hwnd, PickKind::Dict) {
                    set_path(Ed::TagDictPath, &p.display().to_string());
                }
            }
            Btn::TagPromptBrowse => {
                if let Some(p) = pick_path(hwnd, PickKind::Prompt) {
                    set_path(Ed::TagPrompt, &p.display().to_string());
                }
            }
            Btn::TagPromptEdit => edit_tag_prompt(hwnd),
            Btn::MinBrowse => {
                if let Some(p) = pick_path(hwnd, PickKind::Folder) {
                    set_path(Ed::MinDir, &p.display().to_string());
                }
            }
            Btn::MinOpen => {
                let s = config::load();
                let d = if s.minutes_dir.trim().is_empty() { s.output_dir() } else { PathBuf::from(s.minutes_dir.trim()) };
                let _ = std::fs::create_dir_all(&d);
                open_shell(&d.display().to_string());
            }
            Btn::MinReset => set_path(Ed::MinDir, ""),
            Btn::OpenAppDir => open_shell(&app_dir().display().to_string()),
            Btn::OpenLog => {
                let p = app_dir().join("app.log");
                if p.exists() {
                    open_shell(&p.display().to_string());
                } else {
                    toast("ログはまだありません（エラーが起きたときだけ書きます）", true);
                }
            }
        }
    }
    relayout();
}

fn set_path(e: Ed, v: &str) {
    if let Some(h) = with_st(|st| st.edits[e as usize]) {
        unsafe { set_edit_text(h, v) };
    }
    commit_edit(e);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickKind {
    Folder,
    /// 辞書の .json（まだ無いファイル名も指定できる）
    Dict,
    /// 議事録のプロンプトの .md（まだ無いファイル名も指定できる）
    Prompt,
}

/// フォルダか、辞書の .json か、プロンプトの .md を選ぶ
unsafe fn pick_path(hwnd: HWND, kind: PickKind) -> Option<PathBuf> {
    let folder = kind == PickKind::Folder;
    let inited = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
    let r = (|| -> windows::core::Result<PathBuf> {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let mut opts = dlg.GetOptions()? | FOS_FORCEFILESYSTEM;
        if folder {
            opts |= FOS_PICKFOLDERS;
            dlg.SetTitle(w!("保存先フォルダ"))?;
        } else if kind == PickKind::Prompt {
            opts = FILEOPENDIALOGOPTIONS(opts.0 & !FOS_FILEMUSTEXIST.0);
            dlg.SetTitle(w!("議事録のプロンプト（.md）"))?;
            let spec = [COMDLG_FILTERSPEC { pszName: w!("Markdown"), pszSpec: w!("*.md;*.txt") }];
            dlg.SetFileTypes(&spec)?;
        } else {
            // まだ無いファイル名も指定できるように
            opts = FILEOPENDIALOGOPTIONS(opts.0 & !FOS_FILEMUSTEXIST.0);
            dlg.SetTitle(w!("辞書ファイル（dictionary.json）"))?;
            let spec = [COMDLG_FILTERSPEC { pszName: w!("JSON"), pszSpec: w!("*.json") }];
            dlg.SetFileTypes(&spec)?;
            dlg.SetFileName(w!("dictionary.json"))?;
        }
        dlg.SetOptions(opts)?;
        dlg.Show(Some(hwnd))?;
        let item = dlg.GetResult()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(PathBuf::from(s))
    })();
    if inited {
        CoUninitialize();
    }
    r.ok()
}

fn pick_mic(hwnd: HWND) {
    let Some((mics, current, rect)) = with_st(|st| {
        st.mics = audio::list_capture_devices();
        let rect = dropdown_rect(st, Dd::Mic);
        (st.mics.clone(), st.s.mic_device_id.clone(), rect)
    }) else {
        return;
    };
    let k = with_st(|st| st.k).unwrap_or(1.0);
    let chosen = unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        let mut items: Vec<(String, String)> = vec![(String::new(), "既定のマイク（Windows の通信用の既定デバイス）".into())];
        items.extend(mics);
        if !current.is_empty() && !items.iter().any(|(i, _)| *i == current) {
            items.push((current.clone(), "（保存済みのマイク・いまは見つかりません）".into()));
        }
        for (i, (id, name)) in items.iter().enumerate() {
            let t = wide(name);
            let flags = if *id == current { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, i + 1, PCWSTR(t.as_ptr()));
            if i == 0 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
        }
        let r = rect.unwrap_or(R::new(CX, 200.0, 200.0, 32.0));
        let mut pt = POINT { x: (r.x * k) as i32, y: ((r.y + r.h + 4.0) * k) as i32 };
        let _ = ClientToScreen(hwnd, &mut pt);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTBUTTON, pt.x, pt.y, None, hwnd, None).0 as usize;
        let _ = DestroyMenu(menu);
        if cmd == 0 { None } else { items.get(cmd - 1).cloned() }
    };
    if let Some((id, name)) = chosen {
        update_settings(|s| s.mic_device_id = id.clone());
        let name = if id.is_empty() { "既定のマイク".to_string() } else { name };
        let note = if crate::ui::recording_now() { "（次の記録から）" } else { "" };
        toast(format!("マイクを「{name}」にしました{note}"), true);
    }
}

fn save_key(e: Ed) {
    let Some(h) = with_st(|st| st.edits[e as usize]) else { return };
    unsafe {
        let mut key = edit_text(h);
        if key.trim().is_empty() {
            toast("キーを入力してください", false);
            let _ = SetFocus(Some(h));
            return;
        }
        let r = if e == Ed::SxKey { secret::save_key(&key) } else { openrouter::save_key(&key) };
        // 平文のコピーを残さない
        // SAFETY: 0 バイトは有効な UTF-8
        key.as_bytes_mut().iter_mut().for_each(|b| *b = 0);
        set_edit_text(h, "");
        match r {
            Ok(()) => {
                if e == Ed::OrKey {
                    crate::ui::settings_saved();
                }
                toast("キーを暗号化して保存しました", true);
            }
            Err(err) => toast(err, false),
        }
    }
    relayout();
}

/// 文字の入力欄の内容を保存する（変わっていなければ何もしない）
fn commit_edit(e: Ed) {
    if matches!(e, Ed::SxKey | Ed::OrKey) {
        return;
    }
    let Some((h, saved)) = with_st(|st| (st.edits[e as usize], st.edit_saved[e as usize].clone())) else { return };
    let v = unsafe { edit_text(h) }.trim().trim_matches('"').to_string();
    if v == saved {
        return;
    }
    match e {
        Ed::OrModel => {
            if v.is_empty() {
                // 空にはしない（元に戻す）
                unsafe { set_edit_text(h, &saved) };
                toast("モデル ID は空にできません", false);
                return;
            }
            update_settings(|s| s.summary_model = v.clone());
            toast("モデルを保存しました", true);
        }
        Ed::MinModel => {
            if v.is_empty() {
                unsafe { set_edit_text(h, &saved) };
                toast("モデル ID は空にできません", false);
                return;
            }
            update_settings(|s| s.minutes_model = v.clone());
            toast("議事録のモデルを保存しました", true);
        }
        Ed::MinDir => {
            if !v.is_empty() {
                if let Err(err) = std::fs::create_dir_all(&v) {
                    unsafe { set_edit_text(h, &saved) };
                    toast(format!("フォルダを作れません: {err}"), false);
                    return;
                }
            }
            update_settings(|s| s.minutes_dir = v.clone());
            toast(if v.is_empty() { "議事録は文字起こしと同じフォルダに保存します" } else { "議事録の保存先を変更しました" }, true);
        }
        Ed::TagOutDir | Ed::TagDictPath | Ed::TagPrompt | Ed::TagMinDir => {
            let Some(tag) = with_st(|st| st.tag_sel.clone()).flatten() else { return };
            let folder = matches!(e, Ed::TagOutDir | Ed::TagMinDir);
            if !v.is_empty() {
                let ok = if folder {
                    std::fs::create_dir_all(&v).map_err(|err| format!("フォルダを作れません: {err}"))
                } else if Path::new(&v).parent().is_some_and(|p| p.as_os_str().is_empty() || p.is_dir()) {
                    Ok(())
                } else {
                    Err("ファイルを置くフォルダが見つかりません".to_string())
                };
                if let Err(err) = ok {
                    unsafe { set_edit_text(h, &saved) };
                    toast(err, false);
                    return;
                }
            }
            let val = if v.is_empty() { None } else { Some(v.clone()) };
            update_settings(|s| {
                s.edit_profile(&tag, |p| match e {
                    Ed::TagOutDir => p.output_dir = val,
                    Ed::TagDictPath => p.dictionary_path = val,
                    Ed::TagPrompt => p.minutes_prompt_path = val,
                    _ => p.minutes_dir = val,
                })
            });
            let what = match e {
                Ed::TagOutDir => "文字起こしの保存先",
                Ed::TagDictPath => "辞書",
                Ed::TagPrompt => "議事録のプロンプト",
                _ => "議事録の保存先",
            };
            toast(if v.is_empty() { format!("「{tag}」の{what}を既定に戻しました") } else { format!("「{tag}」の{what}を変更しました") }, true);
        }
        Ed::OutDir => {
            if !v.is_empty() {
                if let Err(err) = std::fs::create_dir_all(&v) {
                    unsafe { set_edit_text(h, &saved) };
                    toast(format!("フォルダを作れません: {err}"), false);
                    return;
                }
            }
            update_settings(|s| s.output_dir = v.clone());
            toast(if v.is_empty() { "保存先を既定に戻しました" } else { "保存先を変更しました" }, true);
        }
        Ed::DictPath => {
            if !v.is_empty() {
                let parent_ok = Path::new(&v).parent().is_some_and(|p| p.as_os_str().is_empty() || p.is_dir());
                if !parent_ok {
                    unsafe { set_edit_text(h, &saved) };
                    toast("辞書を置くフォルダが見つかりません", false);
                    return;
                }
            }
            update_settings(|s| s.dictionary_path = v.clone());
            toast(if v.is_empty() { "辞書の場所を既定に戻しました" } else { "辞書の場所を変更しました" }, true);
        }
        _ => {}
    }
    unsafe { set_edit_text(h, &v) };
    with_st(|st| st.edit_saved[e as usize] = v);
    relayout();
}

fn edit_of(h: HWND) -> Option<Ed> {
    with_st(|st| st.edits.iter().position(|e| *e == h)).flatten().map(|i| EDITS[i].0)
}

/// 入力欄で Enter / Esc / Tab を扱う
unsafe extern "system" fn edit_subclass(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        WM_KEYDOWN if wp.0 as u16 == VK_RETURN.0 => {
            if let Ok(p) = GetParent(h) {
                let _ = PostMessageW(Some(p), WM_APP_EDIT_ENTER, WPARAM(h.0 as usize), LPARAM(0));
            }
            return LRESULT(0);
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            if let Ok(p) = GetParent(h) {
                let _ = PostMessageW(Some(p), WM_APP_EDIT_ESC, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }
        WM_KEYDOWN if wp.0 as u16 == VK_TAB.0 => {
            // 同じページの入力欄を順に移る
            let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let next = with_st(|st| {
                let on_page: Vec<HWND> = EDITS.iter().enumerate().filter(|(_, (_, p, _))| *p == st.page).map(|(i, _)| st.edits[i]).collect();
                let i = on_page.iter().position(|e| *e == h)?;
                let n = on_page.len();
                Some(on_page[if back { (i + n - 1) % n } else { (i + 1) % n }])
            })
            .flatten();
            if let Some(n) = next {
                let _ = SetFocus(Some(n));
            }
            return LRESULT(0);
        }
        // Enter・Tab でビープを鳴らさない
        WM_CHAR if matches!(wp.0 as u16, 0x0D | 0x09 | 0x1B) => return LRESULT(0),
        _ => {}
    }
    DefSubclassProc(h, msg, wp, lp)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wp.0 as *mut _);
            SetTextColor(hdc, FG);
            SetBkColor(hdc, INPUT_BG);
            let br = with_st(|st| st.edit_brush).unwrap_or_default();
            LRESULT(br.0 as isize)
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse_pos(lp);
            if let Some(sld) = with_st(|st| st.drag).flatten() {
                slider_set(sld, x);
                return LRESULT(0);
            }
            let a = hit(x, y);
            let changed = with_st(|st| {
                let c = st.hover != a;
                st.hover = a;
                c
            })
            .unwrap_or(false);
            if changed {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_ => {
            with_st(|st| st.hover = None);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
            let hot = with_st(|st| st.hover.is_some() || st.drag.is_some()).unwrap_or(false);
            if hot {
                if let Ok(c) = LoadCursorW(None, IDC_HAND) {
                    SetCursor(Some(c));
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse_pos(lp);
            // 入力中の欄から離れる（欄の内容はここで保存される）
            let _ = SetFocus(Some(hwnd));
            let a = hit(x, y);
            with_st(|st| st.pressed = a);
            if let Some(Act::Slider(s)) = a {
                with_st(|st| st.drag = Some(s));
                SetCapture(hwnd);
                slider_set(s, x);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = mouse_pos(lp);
            if with_st(|st| st.drag.take()).flatten().is_some() {
                let _ = ReleaseCapture();
                toast("表示を保存しました", true);
                return LRESULT(0);
            }
            let pressed = with_st(|st| st.pressed.take()).flatten();
            let a = hit(x, y);
            if a.is_some() && a == pressed {
                activate(a.unwrap());
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let key = wp.0 as u16;
            let cur = with_st(|st| st.page as usize).unwrap_or(0);
            let n = PAGES.len();
            if key == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
            } else if (ctrl && key == VK_TAB.0 && !shift) || key == VK_DOWN.0 {
                set_page(Page::from_index((cur + 1) % n));
            } else if (ctrl && key == VK_TAB.0 && shift) || key == VK_UP.0 {
                set_page(Page::from_index((cur + n - 1) % n));
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let code = ((wp.0 >> 16) & 0xFFFF) as u32;
            let h = HWND(lp.0 as *mut _);
            // EN_SETFOCUS = 0x100, EN_KILLFOCUS = 0x200
            if code == 0x0100 || code == 0x0200 {
                if code == 0x0200 {
                    if let Some(e) = edit_of(h) {
                        commit_edit(e);
                    }
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_APP_EDIT_ENTER => {
            let h = HWND(wp.0 as *mut _);
            match edit_of(h) {
                Some(Ed::SxKey) => save_key(Ed::SxKey),
                Some(Ed::OrKey) => save_key(Ed::OrKey),
                Some(_) => {
                    let _ = SetFocus(Some(hwnd));
                }
                None => {}
            }
            LRESULT(0)
        }
        WM_APP_EDIT_ESC => {
            let _ = SetFocus(Some(hwnd));
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_TOAST => {
            let _ = KillTimer(Some(hwnd), TIMER_TOAST);
            with_st(|st| st.toast = None);
            relayout();
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // 入力途中の欄を保存してから閉じる
            let focused = GetFocus();
            if let Some(e) = edit_of(focused) {
                commit_edit(e);
            }
            HWND_SETTINGS.store(0, Ordering::Relaxed);
            if let Some(st) = ST.with(|c| c.borrow_mut().take()) {
                for f in st.fonts.all() {
                    let _ = DeleteObject(f.into());
                }
                let _ = DeleteObject(st.edit_brush.into());
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
