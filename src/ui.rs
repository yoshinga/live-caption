//! 字幕ウィンドウ。最前面・半透明・角丸。ドラッグで移動、端で大きさを変えられる。
//! 話者ごとに段落を分け、行頭に「話者N」を色付きで出す。ホイールで過去の発言までさかのぼれる。
//! 行頭の「話者N」をクリックすると、その話者に名前を付けられる（記録の途中から。過去の発言にも反映）。
//! 右クリックで操作メニュー。画面共有・録画には映らないようにする。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, Settings};
use crate::mixer::{level, LEVEL_MIC, LEVEL_PC};
use crate::pipeline::{self, Input, Notice, Pipeline};
use crate::secret;
use crate::dict_add;
use crate::minutes;
use crate::openrouter::{self, Summary};
use crate::settings_ui::{self, Page};
use crate::tag_picker;
use crate::soniox::SessionConfig;
use crate::transcript::{self, DisplayPara, Transcript};
use crate::tray;
use crate::util::{fmt_offset, log, wide};

pub const CLASS: PCWSTR = w!("LiveCaptionWindow");
const WM_APP_NOTICE: u32 = WM_APP + 1;
/// 本当に終了する（WM_CLOSE はウィンドウを隠すだけ）
const WM_APP_EXIT: u32 = WM_APP + 4;
/// 二重起動されたとき、既存のウィンドウを表示させる
pub const WM_APP_SHOW: u32 = WM_APP + 5;
/// 記録の開始・停止を切り替える（`live-caption.exe --toggle` から送る。AutoHotkey 等のショートカット用）
pub const WM_APP_TOGGLE: u32 = WM_APP + 6;
/// 辞書に追加する小窓を開く（`live-caption.exe --dict` から送る。wParam=1 なら置き換えのタブで開く）
pub const WM_APP_DICT: u32 = WM_APP + 7;
/// トピック要約の結果が届いた
const WM_APP_SUMMARY: u32 = WM_APP + 8;
/// 議事録の生成が終わった
const WM_APP_MINUTES: u32 = WM_APP + 9;
/// NOTIFYICON_VERSION_4 で、通知（バルーン / トースト）がクリックされた
const NIN_BALLOONUSERCLICK_: u32 = WM_USER + 5;
const TIMER_REPAINT: usize = 1;
const TIMER_CLOSE_FALLBACK: usize = 2;
const TIMER_SUMMARY: usize = 3;
/// タグを選ばないまま、この時間がたったら既定の設定で接続する
const TIMER_GATE: usize = 4;
const GATE_TIMEOUT_MS: u32 = 20_000;
/// 要約に渡す範囲（最後の発言から何分さかのぼるか）と文字数の上限
const SUMMARY_WINDOW_MS: u64 = 10 * 60 * 1000;
const SUMMARY_MAX_CHARS: usize = 12_000;

const MENU_TOGGLE: usize = 1;
const MENU_OPEN_FILE: usize = 2;
const MENU_OPEN_DIR: usize = 3;
const MENU_SETTINGS: usize = 4;
const MENU_EXIT: usize = 9;
const MENU_SHOW: usize = 10;
const MENU_LATEST: usize = 11;
const MENU_TAG: usize = 12;
const MENU_DICT: usize = 13;
const MENU_SUMMARY_NOW: usize = 14;
const MENU_DICT_REPLACE: usize = 16;
const MENU_MINUTES: usize = 17;
const MENU_OPEN_MINUTES: usize = 18;
/// 「話者に名前を付ける」の子メニュー（MENU_SPEAKER_BASE + 話者の並び順）
const MENU_SPEAKER_BASE: usize = 100;

const WDA_NONE_: u32 = 0;
const WDA_EXCLUDEFROMCAPTURE_: u32 = 0x11;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const BG: COLORREF = rgb(30, 31, 37);
const DIVIDER: COLORREF = rgb(52, 54, 63);
const BORDER: COLORREF = rgb(70, 72, 84);
const FG: COLORREF = rgb(236, 237, 242);
const FG_PENDING: COLORREF = rgb(146, 149, 164);
const DIM: COLORREF = rgb(128, 131, 146);
const REC: COLORREF = rgb(240, 92, 92);
const WARN: COLORREF = rgb(240, 184, 82);
const ACCENT: COLORREF = rgb(125, 180, 255);
const METER: COLORREF = rgb(96, 206, 140);
const METER_BG: COLORREF = rgb(54, 56, 66);
const CHIP_ON: COLORREF = rgb(52, 74, 120);
const CHIP_OFF: COLORREF = rgb(46, 48, 58);
const CLOSE_HOVER: COLORREF = rgb(70, 72, 86);
const WM_MOUSELEAVE_: u32 = 0x02A3;
/// 話者ごとの色（話者番号で選ぶ）
const SPEAKER_COLORS: [COLORREF; 6] = [
    rgb(120, 176, 255),
    rgb(112, 214, 150),
    rgb(246, 190, 92),
    rgb(240, 132, 180),
    rgb(176, 150, 255),
    rgb(84, 210, 200),
];

static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static INBOX: Mutex<Vec<Notice>> = Mutex::new(Vec::new());
/// 要約スレッドからの結果（記録の世代, 結果）
static SUMMARY_INBOX: Mutex<Vec<(u64, Result<Summary, String>)>> = Mutex::new(Vec::new());
/// 議事録スレッドからの結果（文字起こしのパス, 書き出した議事録のパス）
static MINUTES_INBOX: Mutex<Vec<(PathBuf, Result<PathBuf, String>)>> = Mutex::new(Vec::new());
/// 画面共有・録画に映さないか（字幕ウィンドウと、タグ・辞書・設定の小窓に適用する）
static CAPTURE_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// 段落 1 つ分の折り返し結果。key が変わったら作り直す
struct ParaLayout {
    key: (u64, i32, i32),
    /// 行ごとの (文字, 確定済みか, 幅)
    lines: Vec<Vec<(char, bool, i32)>>,
}

struct Ui {
    settings: Settings,
    pipeline: Option<Pipeline>,
    transcript: Option<Arc<Mutex<Transcript>>>,
    last_path: Option<PathBuf>,
    /// 状態行に出す一言（警告・保存先など）
    message: String,
    message_is_warn: bool,
    closing: bool,
    hide_from_capture: bool,
    widths: HashMap<(char, i32), i32>,
    icons: tray::Icons,
    taskbar_created: u32,
    /// 表示中の段落（文字起こしが更新されたときだけ作り直す）
    paras: Vec<DisplayPara>,
    layouts: Vec<Option<ParaLayout>>,
    /// 最新から何 px さかのぼっているか（0 = 最新を追いかける）
    scroll_px: i32,
    last_total_h: i32,
    last_line_h: i32,
    /// 状態行のタグ表示（クリックでタグを選ぶ）の位置。クライアント座標
    chip_rect: RECT,
    /// 左上の「－」（字幕を隠す）の位置とホバー状態
    close_rect: RECT,
    close_hover: bool,
    /// 表示中の話者ラベルの位置（クリックで名前を付ける）。(位置, 接続の回数, 話者番号)
    label_hits: Vec<(RECT, u32, String)>,
    label_hover: Option<(u32, String)>,
    /// トピック要約の状態（記録ごとにリセット）
    summary: SummaryState,
    /// 記録の世代（停止・再開をまたいで古い要約結果が混ざらないように）
    rec_gen: u64,
    /// 議事録を作っている文字起こしの数
    minutes_busy: usize,
    /// 最後に作った議事録
    last_minutes: Option<PathBuf>,
    /// 通知をクリックしたときに開くファイル
    balloon_target: Option<PathBuf>,
}

#[derive(Default)]
struct SummaryState {
    latest: Option<Summary>,
    /// 最新の要約を作った時刻 "14:05"
    at: String,
    busy: bool,
    error: Option<String>,
    /// 要約文を開いているか（基本は閉じていて、トピックの行を押すと開く）
    expanded: bool,
    /// 前回要約したときの確定文字数（増えていなければ要約しない）
    last_chars: usize,
    /// 次の自動要約の予定
    next_at: Option<std::time::Instant>,
    /// トピックの行の位置（クリックで開閉）
    rect: RECT,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    // 再入（借用中に同期メッセージで wndproc が呼ばれる）しても落ちないよう try_borrow
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn post_notice(n: Notice) {
    INBOX.lock().unwrap().push(n);
    let h = HWND_RAW.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP_NOTICE, WPARAM(0), LPARAM(0));
        }
    }
}

fn caption_hwnd() -> HWND {
    HWND(HWND_RAW.load(Ordering::Relaxed) as *mut _)
}

fn scale(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

pub fn run() {
    let settings = config::load();
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        // 既定は画面下中央（作業領域基準）
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let (x, y, w, h) = if settings.window.len() == 4 && settings.window[2] > 100 && settings.window[3] > 60 {
            (settings.window[0], settings.window[1], settings.window[2], settings.window[3])
        } else {
            let k = windows::Win32::UI::HiDpi::GetDpiForSystem() as f32 / 96.0;
            let w = ((900.0 * k) as i32).min(work.right - work.left - 40);
            let h = (200.0 * k) as i32;
            (work.left + (work.right - work.left - w) / 2, work.bottom - h - (24.0 * k) as i32, w, h)
        };

        let hwnd = CreateWindowExW(
            // トレイに常駐するのでタスクバーには出さない
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
            CLASS,
            w!("Live Caption"),
            // 停止中は字幕を出さない。記録を始めたときに表示する
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        HWND_RAW.store(hwnd.0 as isize, Ordering::Relaxed);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), settings.opacity.max(60), LWA_ALPHA);
        // 角を丸くし、細い枠線を付ける（Windows 11）
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, std::mem::size_of_val(&pref) as u32);
        let border = BORDER;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, std::mem::size_of::<COLORREF>() as u32);
        // 見た目の自動確認（スクリーンショット）用に、環境変数で除外を外せるようにしておく
        let hide = settings.hide_from_capture && std::env::var_os("LIVE_CAPTION_ALLOW_CAPTURE").is_none();
        CAPTURE_HIDDEN.store(hide, Ordering::Relaxed);
        apply_capture_affinity(hwnd);

        UI.with(|u| {
            *u.borrow_mut() = Some(Ui {
                settings,
                pipeline: None,
                transcript: None,
                last_path: None,
                message: String::new(),
                message_is_warn: false,
                closing: false,
                hide_from_capture: hide,
                widths: HashMap::new(),
                icons: tray::Icons::new(),
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
                paras: Vec::new(),
                layouts: Vec::new(),
                scroll_px: 0,
                last_total_h: 0,
                last_line_h: 24,
                chip_rect: RECT::default(),
                close_rect: RECT::default(),
                close_hover: false,
                label_hits: Vec::new(),
                label_hover: None,
                summary: SummaryState::default(),
                minutes_busy: 0,
                last_minutes: None,
                balloon_target: None,
                rec_gen: 0,
            })
        });
        if let Some(icon) = with_ui(|ui| ui.icons.idle) {
            tray::add(hwnd, icon, "Live Caption");
        }
        SetTimer(Some(hwnd), TIMER_REPAINT, 100, None);
        // 起動しただけでは記録しない（右クリック →「文字起こしを開始」で始める）。自動確認用に環境変数で開始できる
        if std::env::var_os("LIVE_CAPTION_AUTOSTART").is_some() {
            start_recording(hwnd);
        }
        // 見た目の自動確認用: LIVE_CAPTION_OPEN_SETTINGS=<ページ番号 0..6> で設定ウィンドウを開いて起動する
        if let Some(v) = std::env::var_os("LIVE_CAPTION_OPEN_SETTINGS") {
            let page = match v.to_string_lossy().trim() {
                "1" => Page::Soniox,
                "2" => Page::Summary,
                "3" => Page::Minutes,
                "4" => Page::Files,
                "5" => Page::Tags,
                "6" => Page::About,
                _ => Page::Display,
            };
            settings_ui::open(hwnd, page);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// 設定ウィンドウから呼ばれる。文字サイズと背景の濃さをその場で反映して保存する
pub fn apply_appearance(font_size: i32, opacity: u8) {
    let hwnd = caption_hwnd();
    let changed = with_ui(|ui| {
        let fs = font_size.clamp(settings_ui::FONT_MIN, settings_ui::FONT_MAX);
        let changed = ui.settings.font_size != fs || ui.settings.opacity != opacity;
        ui.settings.font_size = fs;
        ui.settings.opacity = opacity;
        if changed {
            save_settings_keep_window(ui);
        }
        changed
    })
    .unwrap_or(false);
    if changed {
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), opacity.max(60), LWA_ALPHA);
        }
        invalidate(hwnd);
    }
}

/// トレイアイコン（記録中は赤）とツールチップを今の状態に合わせる
fn refresh_tray(hwnd: HWND) {
    with_ui(|ui| {
        let (icon, tip) = match &ui.pipeline {
            Some(p) if p.stopping() => (ui.icons.recording, "Live Caption — 保存中…".to_string()),
            Some(_) => (ui.icons.recording, "Live Caption — 記録中".to_string()),
            None => (ui.icons.idle, "Live Caption — 停止中".to_string()),
        };
        tray::set(hwnd, icon, &tip);
    });
}

fn window_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

fn show_window(hwnd: HWND, show: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        if show {
            // 最前面を付け直す（他の最前面ウィンドウの下に回っていることがある）
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

fn start_recording(hwnd: HWND) {
    start_recording_inner();
    refresh_tray(hwnd);
    match with_ui(|ui| (ui.pipeline.is_some(), ui.message.clone())) {
        Some((true, _)) => {
            restart_summary_timer(hwnd);
            show_window(hwnd, true);
            // 何の記録かをすぐ選べるよう、タグの小窓を開く。タグが決まるまで（小窓を閉じるまで）
            // Soniox には接続せず音声をためておき、決まったらそのタグの設定（辞書の用語など）で接続する
            unsafe {
                SetTimer(Some(hwnd), TIMER_GATE, GATE_TIMEOUT_MS, None);
            }
            open_tag_picker(hwnd);
            if !tag_picker::is_open() {
                release_gate(hwnd);
            }
        }
        Some((false, msg)) if !msg.is_empty() => {
            notify(hwnd, &msg, None);
            // キーが無くて始められなかったときは、その場で入れられるよう設定を開く
            if secret::load_api_key().is_none() {
                settings_ui::open(hwnd, Page::Soniox);
            }
        }
        _ => {}
    }
    invalidate(hwnd);
}

fn is_recording() -> bool {
    with_ui(|ui| ui.pipeline.is_some()).unwrap_or(false)
}

/// 設定画面から記録中かどうかを見る
pub fn recording_now() -> bool {
    is_recording()
}

fn start_recording_inner() {
    with_ui(|ui| {
        if ui.pipeline.is_some() {
            return;
        }
        let Some(api_key) = secret::load_api_key() else {
            ui.message = "Soniox の APIキーがありません（右クリック →「設定」→「文字起こし」で入れる）".into();
            ui.message_is_warn = true;
            return;
        };
        // タグはまだ決まっていないので既定の設定で始める（タグが決まったら release_gate / set_tag で切り替える）
        config::set_active_tag(None);
        ui.settings = config::load();
        let dict = config::load_dictionary_for(&ui.settings);
        let cfg = SessionConfig {
            api_key,
            model: ui.settings.model.clone(),
            language_hints: ui.settings.language_hints.clone(),
            terms: dict.terms.clone(),
        };
        let path = transcript::new_path(&ui.settings.output_dir());
        let mut tr = Transcript::new(path.clone(), ui.settings.model.clone(), dict);
        tr.set_fillers(fillers_of(&ui.settings));
        let t = Arc::new(Mutex::new(tr));
        let notify: pipeline::Notify = Arc::new(post_notice);
        let p = pipeline::start(Input::Live { mic_device_id: ui.settings.mic_device_id.clone() }, cfg, true, t.clone(), notify);
        ui.pipeline = Some(p);
        ui.transcript = Some(t);
        ui.rec_gen += 1;
        ui.summary = SummaryState::default();
        ui.paras.clear();
        ui.layouts.clear();
        ui.scroll_px = 0;
        ui.last_total_h = 0;
        ui.last_path = Some(path.clone());
        ui.message = format!("記録先: {}", path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
        ui.message_is_warn = false;
    });
}

fn stop_recording(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_SUMMARY);
        let _ = KillTimer(Some(hwnd), TIMER_GATE);
    }
    with_ui(|ui| {
        if let Some(p) = &ui.pipeline {
            p.stop();
            ui.message = "停止中… 残りを確定しています".into();
            ui.message_is_warn = false;
        }
    });
    refresh_tray(hwnd);
}

fn refresh_paras(ui: &mut Ui) {
    if let Some(t) = &ui.transcript {
        ui.paras = t.lock().unwrap().display_paras();
    }
}

fn handle_notices(hwnd: HWND) {
    let notices: Vec<Notice> = std::mem::take(&mut *INBOX.lock().unwrap());
    let mut close_now = false;
    let mut updated = false;
    let mut finished: Option<String> = None;
    let mut minutes_for: Option<PathBuf> = None;
    for n in notices {
        match n {
            Notice::Update => updated = true,
            Notice::Warn(m) => {
                with_ui(|ui| {
                    ui.message = m;
                    ui.message_is_warn = true;
                });
            }
            Notice::Done { error } => {
                updated = true;
                with_ui(|ui| {
                    ui.pipeline = None;
                    // タグを付けて改名していることがあるので、実際のファイルの場所を取り直す
                    if let Some(t) = &ui.transcript {
                        ui.last_path = Some(t.lock().unwrap().path.clone());
                    }
                    let name = ui
                        .last_path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    // 何も話されなかった記録は残さない
                    let empty = ui.transcript.as_ref().map(|t| t.lock().unwrap().is_empty()).unwrap_or(true);
                    if empty && error.is_none() {
                        if let Some(p) = &ui.last_path {
                            let _ = std::fs::remove_file(p);
                        }
                        ui.last_path = None;
                        ui.message = "停止しました（発言がなかったので保存していません）".into();
                        ui.message_is_warn = false;
                    } else if let Some(e) = error {
                        ui.message = format!("停止しました: {e}（{name} に保存済み）");
                        ui.message_is_warn = true;
                    } else {
                        ui.message = format!("保存しました: {name}");
                        ui.message_is_warn = false;
                    }
                    // 保存できた文字起こしから議事録を作る（終了の途中ならプロセスごと終わるので作らない）。
                    // ui.settings はタグの設定を重ねたもの
                    if !ui.closing && config::load().for_tag(config::active_tag().as_deref()).minutes_enabled {
                        if let Some(p) = ui.last_path.clone().filter(|p| p.exists()) {
                            ui.message.push_str("。議事録を作成しています…");
                            minutes_for = Some(p);
                        }
                    }
                    // 記録が終わったら字幕は消す（次の記録とは別の文字起こしなので）
                    ui.transcript = None;
                    config::set_active_tag(None);
                    ui.settings = config::load();
                    ui.summary = SummaryState::default();
                    ui.paras.clear();
                    ui.layouts.clear();
                    ui.scroll_px = 0;
                    ui.last_total_h = 0;
                    finished = Some(ui.message.clone());
                    if ui.closing {
                        close_now = true;
                    }
                });
            }
        }
    }
    if updated {
        with_ui(refresh_paras);
    }
    // 記録が終わったら字幕を隠し、保存結果はトレイの通知で知らせる
    if let Some(msg) = finished {
        if !close_now {
            show_window(hwnd, false);
            let target = with_ui(|ui| ui.last_path.clone()).flatten();
            notify(hwnd, &msg, target);
        }
    }
    if let Some(p) = minutes_for {
        start_minutes(hwnd, p);
    }
    refresh_tray(hwnd);
    unsafe {
        if close_now {
            let _ = DestroyWindow(hwnd);
        } else {
            invalidate(hwnd);
        }
    }
}

fn open_path(p: &std::path::Path) {
    let w = wide(&p.to_string_lossy());
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(w.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

fn show_menu(hwnd: HWND) {
    let has_key = openrouter::load_key().is_some();
    let Some((recording, has_file, scrolled, speakers, minutes_busy, has_minutes)) = with_ui(|ui| {
        // 今の接続で出てきた話者と、付いている名前
        let speakers: Vec<(u32, String, Option<String>)> = match (&ui.pipeline, &ui.transcript) {
            (Some(_), Some(t)) => {
                let t = t.lock().unwrap();
                let session = t.current_session();
                t.current_speakers().into_iter().map(|sp| (session, sp.clone(), t.speaker_name(session, &sp))).collect()
            }
            _ => Vec::new(),
        };
        (
            ui.pipeline.is_some(),
            ui.last_path.as_ref().is_some_and(|p| p.exists()),
            ui.scroll_px > 0,
            speakers,
            ui.minutes_busy > 0,
            ui.last_minutes.as_ref().is_some_and(|p| p.exists()),
        )
    }) else {
        return;
    };
    let cmd = unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        let add = |id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
            let t = wide(text);
            let _ = AppendMenuW(menu, flags, id, PCWSTR(t.as_ptr()));
        };
        add(MENU_SHOW, if window_visible(hwnd) { "字幕ウィンドウを隠す" } else { "字幕ウィンドウを表示" }, if recording { MF_STRING } else { MF_GRAYED });
        if scrolled {
            add(MENU_LATEST, "最新の発言に戻る\tEnd", MF_STRING);
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(MENU_TAG, "タグを付ける・変える…", if recording { MF_STRING } else { MF_GRAYED });
        {
            let label = wide("話者に名前を付ける");
            if speakers.is_empty() {
                let _ = AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(label.as_ptr()));
            } else {
                let sub = CreatePopupMenu().unwrap_or_default();
                for (i, (_, sp, name)) in speakers.iter().enumerate() {
                    let t = match name {
                        Some(n) => wide(&format!("話者{sp}（{n}）…")),
                        None => wide(&format!("話者{sp}…")),
                    };
                    let _ = AppendMenuW(sub, MF_STRING, MENU_SPEAKER_BASE + i, PCWSTR(t.as_ptr()));
                }
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(label.as_ptr()));
            }
        }
        add(MENU_TOGGLE, if recording { "停止して保存" } else { "文字起こしを開始" }, MF_STRING);
        add(MENU_OPEN_FILE, "文字起こしファイルを開く", if has_file { MF_STRING } else { MF_GRAYED });
        add(MENU_OPEN_DIR, "保存フォルダを開く", MF_STRING);
        add(MENU_SUMMARY_NOW, "トピックを今すぐ要約", if recording && has_key { MF_STRING } else { MF_GRAYED });
        if minutes_busy {
            add(0, "議事録を作成しています…", MF_GRAYED);
        } else {
            add(MENU_MINUTES, "この文字起こしから議事録を作る", if !recording && has_file && has_key { MF_STRING } else { MF_GRAYED });
        }
        if has_minutes {
            add(MENU_OPEN_MINUTES, "議事録を開く", MF_STRING);
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(MENU_DICT_REPLACE, "置き換え辞書に追加（聞き間違いを直す）…", MF_STRING);
        add(MENU_DICT, "辞書に用語を追加…", MF_STRING);
        add(MENU_SETTINGS, "設定…", MF_STRING);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(MENU_EXIT, "終了", MF_STRING);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let r = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        r.0 as usize
    };
    match cmd {
        MENU_SHOW => show_window(hwnd, !window_visible(hwnd)),
        MENU_LATEST => scroll_to(hwnd, 0),
        MENU_TOGGLE => {
            if recording {
                stop_recording(hwnd);
            } else {
                start_recording(hwnd);
            }
        }
        MENU_OPEN_FILE => {
            if let Some(Some(p)) = with_ui(|ui| ui.last_path.clone()) {
                open_path(&p);
            }
        }
        MENU_OPEN_DIR => {
            if let Some(d) = with_ui(|ui| ui.settings.output_dir()) {
                let _ = std::fs::create_dir_all(&d);
                open_path(&d);
            }
        }
        MENU_TAG => open_tag_picker(hwnd),
        MENU_SUMMARY_NOW => run_summary(hwnd, true),
        MENU_MINUTES => {
            if let Some(Some(p)) = with_ui(|ui| ui.last_path.clone()) {
                start_minutes(hwnd, p);
            }
        }
        MENU_OPEN_MINUTES => {
            if let Some(Some(p)) = with_ui(|ui| ui.last_minutes.clone()) {
                open_path(&p);
            }
        }
        c if c >= MENU_SPEAKER_BASE && c - MENU_SPEAKER_BASE < speakers.len() => {
            let (session, sp, _) = &speakers[c - MENU_SPEAKER_BASE];
            open_speaker_picker(hwnd, *session, sp.clone());
        }
        MENU_DICT => dict_add::open(hwnd, recording, dict_add::Mode::Term),
        MENU_DICT_REPLACE => dict_add::open(hwnd, recording, dict_add::Mode::Replace),
        MENU_SETTINGS => settings_ui::open(hwnd, Page::Display),
        MENU_EXIT => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_EXIT, WPARAM(0), LPARAM(0));
        },
        _ => {}
    }
    invalidate(hwnd);
}

/// 文字サイズなどだけを保存する（ディスク上の他の項目は手で書き換えられているかもしれないので読み直す）
fn save_settings_keep_window(ui: &Ui) {
    let mut s = config::load();
    s.font_size = ui.settings.font_size;
    s.opacity = ui.settings.opacity;
    config::save(&s);
}

fn save_window_rect(hwnd: HWND) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rc);
    }
    let mut s = config::load();
    s.window = vec![rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top];
    config::save(&s);
}

fn scroll_to(hwnd: HWND, px: i32) {
    with_ui(|ui| ui.scroll_px = px.max(0));
    invalidate(hwnd);
}

fn scroll_by(hwnd: HWND, delta_px: i32) {
    with_ui(|ui| ui.scroll_px = (ui.scroll_px + delta_px).max(0));
    invalidate(hwnd);
}

fn change_font(hwnd: HWND, delta: i32) {
    let v = with_ui(|ui| {
        ui.settings.font_size = (ui.settings.font_size + delta).clamp(settings_ui::FONT_MIN, settings_ui::FONT_MAX);
        save_settings_keep_window(ui);
        ui.settings.font_size
    });
    if let Some(v) = v {
        settings_ui::sync_font(v);
    }
    invalidate(hwnd);
}

fn font(px: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -px,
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
    }
}

fn fill(hdc: HDC, l: i32, t: i32, r: i32, b: i32, c: COLORREF) {
    unsafe {
        let br = CreateSolidBrush(c);
        FillRect(hdc, &RECT { left: l, top: t, right: r, bottom: b }, br);
        let _ = DeleteObject(br.into());
    }
}

fn fill_round(hdc: HDC, l: i32, t: i32, r: i32, b: i32, radius: i32, c: COLORREF) {
    unsafe {
        let br = CreateSolidBrush(c);
        let pen = CreatePen(PS_SOLID, 1, c);
        let ob = SelectObject(hdc, br.into());
        let op = SelectObject(hdc, pen.into());
        let _ = RoundRect(hdc, l, t, r, b, radius, radius);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
        let _ = DeleteObject(br.into());
        let _ = DeleteObject(pen.into());
    }
}

fn text_width(hdc: HDC, s: &str) -> i32 {
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE::default();
    unsafe {
        let _ = GetTextExtentPoint32W(hdc, &w, &mut sz);
    }
    sz.cx
}

fn text_out(hdc: HDC, x: i32, y: i32, s: &str, c: COLORREF) -> i32 {
    let w: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        SetTextColor(hdc, c);
        let _ = TextOutW(hdc, x, y, &w);
    }
    text_width(hdc, s)
}

fn char_width(hdc: HDC, cache: &mut HashMap<(char, i32), i32>, c: char, font_px: i32) -> i32 {
    *cache.entry((c, font_px)).or_insert_with(|| {
        let mut buf = [0u16; 2];
        let s = c.encode_utf16(&mut buf);
        let mut sz = SIZE::default();
        unsafe {
            let _ = GetTextExtentPoint32W(hdc, s, &mut sz);
        }
        sz.cx
    })
}

/// (文字列, 確定済みか) の並びを幅 width で折り返した行に分ける
fn wrap(hdc: HDC, cache: &mut HashMap<(char, i32), i32>, runs: &[(&str, bool)], width: i32, font_px: i32) -> Vec<Vec<(char, bool, i32)>> {
    let mut lines: Vec<Vec<(char, bool, i32)>> = vec![Vec::new()];
    let mut x = 0;
    for (text, fin) in runs {
        for c in text.chars() {
            if c == '\n' {
                lines.push(Vec::new());
                x = 0;
                continue;
            }
            let cw = char_width(hdc, cache, c, font_px);
            if x + cw > width && x > 0 {
                lines.push(Vec::new());
                x = 0;
                if c == ' ' {
                    continue;
                }
            }
            lines.last_mut().unwrap().push((c, *fin, cw));
            x += cw;
        }
    }
    lines
}

/// 段落の色の番号（DisplayPara::color。0 は薄い灰色）
fn speaker_color(n: usize) -> COLORREF {
    if n == 0 {
        DIM
    } else {
        SPEAKER_COLORS[(n - 1) % SPEAKER_COLORS.len()]
    }
}

fn paint(hwnd: HWND, hdc_win: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        let k = scale(hwnd);
        let px = |v: f32| (v * k).round() as i32;

        let hdc = CreateCompatibleDC(Some(hdc_win));
        let bmp = CreateCompatibleBitmap(hdc_win, w, h);
        let old_bmp = SelectObject(hdc, bmp.into());
        fill(hdc, 0, 0, w, h, BG);
        SetBkMode(hdc, TRANSPARENT);

        with_ui(|ui| {
            let pad = px(18.0);
            // ---- 状態行 ----
            let small = font(px(12.5), 400);
            let of = SelectObject(hdc, small.into());
            let sy = px(9.0);
            let mut x = pad;
            // 左上の「－」: 押すと字幕を隠す（記録は続く）
            {
                let d = px(20.0);
                let (bl, bt) = (pad - px(4.0), sy - px(1.0));
                ui.close_rect = RECT { left: bl, top: bt, right: bl + d, bottom: bt + d };
                if ui.close_hover {
                    fill_round(hdc, bl, bt, bl + d, bt + d, d, CLOSE_HOVER);
                }
                let c = if ui.close_hover { FG } else { DIM };
                let (cx, cy, r) = (bl + d / 2, bt + d / 2, px(4.5));
                let pen = CreatePen(PS_SOLID, px(1.6).max(1), c);
                let op = SelectObject(hdc, pen.into());
                // 横線（最小化のような「隠す」の記号）
                let _ = MoveToEx(hdc, cx - r - 1, cy, None);
                let _ = LineTo(hdc, cx + r + 2, cy);
                SelectObject(hdc, op);
                let _ = DeleteObject(pen.into());
                x += d + px(6.0); // = bl + d + 10
            }
            match &ui.pipeline {
                Some(p) if p.stopping() => {
                    x += text_out(hdc, x, sy, "停止中…", DIM);
                }
                Some(p) if p.waiting() => {
                    let r = px(4.0);
                    let cy = sy + px(9.0);
                    fill_round(hdc, x, cy - r, x + r * 2, cy + r, r * 2, WARN);
                    x += r * 2 + px(7.0);
                    x += text_out(hdc, x, sy, &format!("録音中（タグを決めると文字起こしを始めます）  {}", fmt_offset(p.started.elapsed().as_millis() as u64)), FG);
                }
                Some(p) => {
                    let r = px(4.0);
                    let cy = sy + px(9.0);
                    fill_round(hdc, x, cy - r, x + r * 2, cy + r, r * 2, REC);
                    x += r * 2 + px(7.0);
                    x += text_out(hdc, x, sy, &format!("記録中  {}", fmt_offset(p.started.elapsed().as_millis() as u64)), FG);
                }
                None => {
                    x += text_out(hdc, x, sy, "停止中", DIM);
                }
            }
            // タグ（クリックで選ぶ）
            ui.chip_rect = RECT::default();
            if ui.pipeline.as_ref().is_some_and(|p| !p.stopping()) {
                let tag = ui.transcript.as_ref().and_then(|t| t.lock().unwrap().tag.clone());
                x += px(14.0);
                let label = match &tag {
                    Some(t) => format!("# {t}"),
                    None => "＋ タグを付ける".to_string(),
                };
                let tw = text_width(hdc, &label);
                let (cl, ct, cr, cb) = (x, sy - px(3.0), x + tw + px(18.0), sy + px(19.0));
                fill_round(hdc, cl, ct, cr, cb, px(12.0), if tag.is_some() { CHIP_ON } else { CHIP_OFF });
                text_out(hdc, x + px(9.0), sy, &label, if tag.is_some() { FG } else { ACCENT });
                ui.chip_rect = RECT { left: cl, top: ct, right: cr, bottom: cb };
                x = cr;
            }
            // 入力レベル
            x += px(18.0);
            let bar_h = px(5.0);
            let bar_w = px(42.0);
            let by = sy + px(7.0);
            for (label, lv) in [("自分", level(&LEVEL_MIC)), ("PC", level(&LEVEL_PC))] {
                x += text_out(hdc, x, sy, label, DIM) + px(6.0);
                fill_round(hdc, x, by, x + bar_w, by + bar_h, bar_h, METER_BG);
                // RMS 0.0〜0.25 くらいを 0〜1 に（小さい声でも動いて見えるよう平方根）
                let v = (lv / 0.25).clamp(0.0, 1.0).sqrt();
                let fw = (bar_w as f32 * v) as i32;
                if fw >= bar_h {
                    fill_round(hdc, x, by, x + fw, by + bar_h, bar_h, METER);
                }
                x += bar_w + px(14.0);
            }
            x += px(4.0);
            if ui.scroll_px > 0 {
                text_out_fit(hdc, x, sy, "過去の発言を表示中 — ダブルクリック / End で最新へ", ACCENT, w - pad - x);
            } else if !ui.message.is_empty() {
                text_out_fit(hdc, x, sy, &ui.message, if ui.message_is_warn { WARN } else { DIM }, w - pad - x);
            }
            SelectObject(hdc, of);
            let _ = DeleteObject(small.into());
            let div_y = px(34.0);
            fill(hdc, pad, div_y, w - pad, div_y + 1, DIVIDER);

            // ---- いまのトピック（記録中・要約がオンのとき） ----
            let mut area_top = div_y + px(8.0);
            ui.summary.rect = RECT::default();
            if ui.pipeline.as_ref().is_some_and(|p| !p.stopping()) && ui.settings.summary_enabled {
                area_top = paint_topic(hdc, ui, w, pad, div_y + px(5.0), k) + px(6.0);
            }

            // ---- 字幕 ----
            let area_bottom = h - px(12.0);
            let font_px = px(ui.settings.font_size as f32);
            let body = font(font_px, 400);
            let label_font = font((font_px as f32 * 0.78).round() as i32, 700);
            let of = SelectObject(hdc, label_font.into());
            // ラベルの列幅: 「話者00」〜文字 8 つ分。名前が長ければ「…」で省略する
            let widest = ui.paras.iter().filter(|p| !p.note).map(|p| text_width(hdc, &p.label)).max().unwrap_or(0);
            let label_w = widest.clamp(text_width(hdc, "話者00"), font_px * 8) + px(12.0);
            ui.label_hits.clear();
            let mut ltm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(hdc, &mut ltm);
            SelectObject(hdc, body.into());
            let mut tm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(hdc, &mut tm);
            let line_h = tm.tmHeight + px(3.0);
            let para_gap = px(7.0);
            ui.last_line_h = line_h;

            if ui.paras.is_empty() {
                let hint = if ui.pipeline.is_some() { "話し始めると、ここに文字起こしが表示されます" } else { "右クリック →「文字起こしを開始」で記録を始めます" };
                text_out(hdc, pad, area_top + px(2.0), hint, DIM);
            } else {
                // 段落ごとの折り返し（変わった段落だけ作り直す）
                let text_w_label = (w - pad * 2 - label_w).max(px(80.0));
                let text_w_full = (w - pad * 2).max(px(80.0));
                ui.layouts.resize_with(ui.paras.len(), || None);
                ui.layouts.truncate(ui.paras.len());
                let mut total_h = 0;
                for (i, p) in ui.paras.iter().enumerate() {
                    let tw = if p.note { text_w_full } else { text_w_label };
                    let key = (para_hash(p), tw, font_px);
                    let stale = ui.layouts[i].as_ref().map_or(true, |l| l.key != key);
                    if stale {
                        let lines = wrap(hdc, &mut ui.widths, &[(&p.text, true), (&p.pending, false)], tw, font_px);
                        ui.layouts[i] = Some(ParaLayout { key, lines });
                    }
                    total_h += ui.layouts[i].as_ref().unwrap().lines.len() as i32 * line_h + para_gap;
                }
                total_h -= para_gap;

                // さかのぼり中に新しい発言が増えても、見ている位置がずれないようにする
                let avail = area_bottom - area_top;
                if ui.scroll_px > 0 && total_h > ui.last_total_h {
                    ui.scroll_px += total_h - ui.last_total_h;
                }
                ui.last_total_h = total_h;
                ui.scroll_px = ui.scroll_px.clamp(0, (total_h - avail).max(0));

                let _ = IntersectClipRect(hdc, 0, area_top, w, area_bottom);
                // 下端から上へ積む
                let mut bottom = area_bottom + ui.scroll_px;
                if total_h < avail {
                    // 少ないうちは上から詰めて表示
                    bottom = area_top + total_h;
                }
                for (i, p) in ui.paras.iter().enumerate().rev() {
                    let lay = ui.layouts[i].as_ref().unwrap();
                    let ph = lay.lines.len() as i32 * line_h;
                    let top = bottom - ph;
                    if top < area_bottom && bottom > area_top {
                        let x0 = if p.note { pad } else { pad + label_w };
                        if !p.note {
                            SelectObject(hdc, label_font.into());
                            let ly = top + (tm.tmAscent - ltm.tmAscent);
                            if let Some(sp) = p.speaker.as_ref().filter(|_| p.clickable) {
                                let r = RECT { left: pad - px(5.0), top, right: pad + label_w - px(7.0), bottom: top + line_h };
                                if ui.label_hover.as_ref().is_some_and(|(s, h)| *s == p.session && h == sp) {
                                    fill_round(hdc, r.left, r.top, r.right, r.bottom, px(8.0), CLOSE_HOVER);
                                }
                                ui.label_hits.push((r, p.session, sp.clone()));
                            }
                            text_out_fit(hdc, pad, ly, &p.label, speaker_color(p.color), label_w - px(12.0));
                            SelectObject(hdc, body.into());
                        }
                        let mut y = top;
                        for line in &lay.lines {
                            if y + line_h > area_top && y < area_bottom {
                                let mut x = x0;
                                let mut a = 0;
                                while a < line.len() {
                                    let fin = line[a].1;
                                    let mut b = a;
                                    let mut s = String::new();
                                    let mut wsum = 0;
                                    while b < line.len() && line[b].1 == fin {
                                        s.push(line[b].0);
                                        wsum += line[b].2;
                                        b += 1;
                                    }
                                    let color = if p.note { DIM } else if fin { FG } else { FG_PENDING };
                                    text_out(hdc, x, y, &s, color);
                                    x += wsum;
                                    a = b;
                                }
                            }
                            y += line_h;
                        }
                    }
                    bottom = top - para_gap;
                    if bottom < area_top {
                        break;
                    }
                }
                SelectClipRgn(hdc, None);
            }
            SelectObject(hdc, of);
            let _ = DeleteObject(body.into());
            let _ = DeleteObject(label_font.into());
        });

        let _ = BitBlt(hdc_win, 0, 0, w, h, Some(hdc), 0, 0, SRCCOPY);
        SelectObject(hdc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(hdc);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            // 端は大きさ変更、それ以外はドラッグで移動
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut rc = RECT::default();
            let _ = GetWindowRect(hwnd, &mut rc);
            let b = (7.0 * scale(hwnd)) as i32;
            let l = x < rc.left + b;
            let r = x >= rc.right - b;
            let t = y < rc.top + b;
            let btm = y >= rc.bottom - b;
            let code = match (l, r, t, btm) {
                (true, _, true, _) => HTTOPLEFT,
                (_, true, true, _) => HTTOPRIGHT,
                (true, _, _, true) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, _, _, _) => HTLEFT,
                (_, true, _, _) => HTRIGHT,
                (_, _, true, _) => HTTOP,
                (_, _, _, true) => HTBOTTOM,
                _ => {
                    // タグ表示と「－」の上だけはクリックできるようにする
                    let mut pt = POINT { x, y };
                    let _ = ScreenToClient(hwnd, &mut pt);
                    let (chip, close) = with_ui(|ui| (ui.chip_rect, ui.close_rect)).unwrap_or_default();
                    if in_rect(&chip, pt.x, pt.y) || in_rect(&close, pt.x, pt.y) || label_at(pt.x, pt.y).is_some()
                        || with_ui(|ui| in_rect(&ui.summary.rect, pt.x, pt.y)).unwrap_or(false)
                    {
                        HTCLIENT
                    } else {
                        HTCAPTION
                    }
                }
            };
            LRESULT(code as isize)
        }
        WM_LBUTTONUP => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let (chip, close) = with_ui(|ui| (ui.chip_rect, ui.close_rect)).unwrap_or_default();
            if in_rect(&close, x, y) {
                hide_caption(hwnd);
            } else if in_rect(&chip, x, y) {
                open_tag_picker(hwnd);
            } else if let Some((session, sp)) = label_at(x, y) {
                open_speaker_picker(hwnd, session, sp);
            } else if with_ui(|ui| in_rect(&ui.summary.rect, x, y)).unwrap_or(false) {
                click_topic(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            set_close_hover(hwnd, with_ui(|ui| in_rect(&ui.close_rect, x, y)).unwrap_or(false));
            set_label_hover(hwnd, label_at(x, y));
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut tme);
            LRESULT(0)
        }
        WM_MOUSELEAVE_ => {
            set_close_hover(hwnd, false);
            set_label_hover(hwnd, None);
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
            let _ = SetCursor(LoadCursorW(None, IDC_HAND).ok());
            LRESULT(1)
        }
        WM_NCRBUTTONUP | WM_CONTEXTMENU => {
            show_menu(hwnd);
            LRESULT(0)
        }
        // タイトルバー扱いの領域でのダブルクリックは最大化ではなく「最新へ戻る」
        WM_NCLBUTTONDBLCLK => {
            scroll_to(hwnd, 0);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
            let keys = (wp.0 & 0xFFFF) as u32;
            if keys & 0x0008 /* MK_CONTROL */ != 0 {
                change_font(hwnd, if delta > 0 { 1 } else { -1 });
            } else {
                let line_h = with_ui(|ui| ui.last_line_h).unwrap_or(24);
                // 1 ノッチ = 3 行。上に回すと過去へ
                scroll_by(hwnd, delta * 3 * line_h / 120);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let line_h = with_ui(|ui| ui.last_line_h).unwrap_or(24);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let page = (rc.bottom - (60.0 * scale(hwnd)) as i32).max(line_h);
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_END => scroll_to(hwnd, 0),
                VK_HOME => scroll_to(hwnd, i32::MAX / 2),
                VK_UP => scroll_by(hwnd, line_h),
                VK_DOWN => scroll_by(hwnd, -line_h),
                VK_PRIOR => scroll_by(hwnd, page),
                VK_NEXT => scroll_by(hwnd, -page),
                _ => {}
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lp.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize = POINT { x: 320, y: 100 };
            LRESULT(0)
        }
        WM_SIZE => {
            invalidate(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint(hwnd, hdc);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER_SUMMARY {
                run_summary(hwnd, false);
            } else if wp.0 == TIMER_GATE {
                release_gate(hwnd);
            } else if wp.0 == TIMER_CLOSE_FALLBACK {
                // 確定待ちが終わらなくても閉じる（ファイルは途中まで保存されている）
                with_ui(|ui| {
                    if let Some(p) = &ui.pipeline {
                        p.cancel();
                    }
                });
                let _ = DestroyWindow(hwnd);
            } else if window_visible(hwnd) {
                invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_NOTICE => {
            handle_notices(hwnd);
            LRESULT(0)
        }
        WM_APP_SUMMARY => {
            handle_summary_results(hwnd);
            LRESULT(0)
        }
        WM_APP_MINUTES => {
            handle_minutes_results(hwnd);
            LRESULT(0)
        }
        // Alt+F4 などはウィンドウを隠すだけ（記録はトレイで続く）
        WM_CLOSE => {
            show_window(hwnd, false);
            LRESULT(0)
        }
        WM_APP_SHOW => {
            // 停止中は字幕を出さず、開始できるようメニューを出す
            if is_recording() {
                show_window(hwnd, true);
            } else {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_DICT => {
            let mode = if wp.0 == 1 { dict_add::Mode::Replace } else { dict_add::Mode::Term };
            dict_add::open(hwnd, is_recording(), mode);
            LRESULT(0)
        }
        WM_APP_TOGGLE => {
            let recording = with_ui(|ui| ui.pipeline.is_some()).unwrap_or(false);
            if recording {
                stop_recording(hwnd);
            } else {
                start_recording(hwnd);
            }
            invalidate(hwnd);
            LRESULT(0)
        }
        tray::WM_APP_TRAY => {
            // NOTIFYICON_VERSION_4: LOWORD(lParam) がイベント
            match (lp.0 & 0xFFFF) as u32 {
                WM_LBUTTONUP => {
                    if is_recording() {
                        show_window(hwnd, !window_visible(hwnd));
                    } else {
                        show_menu(hwnd);
                    }
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                // 通知をクリックしたら、その通知のファイル（文字起こし / 議事録）を開く
                NIN_BALLOONUSERCLICK_ => {
                    if let Some(Some(p)) = with_ui(|ui| ui.balloon_target.clone()) {
                        if p.exists() {
                            open_path(&p);
                        }
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_EXIT => {
            let wait = with_ui(|ui| {
                if ui.pipeline.is_some() && !ui.closing {
                    ui.closing = true;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if wait {
                stop_recording(hwnd);
                SetTimer(Some(hwnd), TIMER_CLOSE_FALLBACK, 10_000, None);
            } else {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            save_window_rect(hwnd);
            tray::remove(hwnd);
            HWND_RAW.store(0, Ordering::Relaxed);
            log("終了");
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            let tc = with_ui(|ui| ui.taskbar_created).unwrap_or(0);
            if tc != 0 && msg == tc {
                // エクスプローラーが再起動したらトレイアイコンを付け直す
                if let Some(icon) = with_ui(|ui| ui.icons.idle) {
                    tray::add(hwnd, icon, "Live Caption");
                    refresh_tray(hwnd);
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }
}

/// 段落の中身のハッシュ（折り返しのキャッシュが古いか判定する）
fn para_hash(p: &DisplayPara) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    p.text.hash(&mut h);
    p.pending.hash(&mut h);
    p.note.hash(&mut h);
    h.finish()
}

/// 字幕ウィンドウを描き直す（タグの小窓が閉じたときなど）
pub fn refresh() {
    let h = caption_hwnd();
    if !h.0.is_null() {
        invalidate(h);
    }
}

/// タグの小窓を開く。決めたタグをこの記録に付け、ファイル名を変える
fn open_tag_picker(hwnd: HWND) {
    let Some(Some(current)) = with_ui(|ui| {
        ui.pipeline.as_ref()?;
        Some(ui.transcript.as_ref().and_then(|t| t.lock().unwrap().tag.clone()))
    }) else {
        return;
    };
    let spec = tag_picker::Spec::tag(&current);
    tag_picker::open(hwnd, spec, current, move |tag| {
        if let Some(tag) = tag {
            set_tag(hwnd, tag);
        }
    });
}

/// 話者の名前を選ぶ小窓を開く（記録中だけ）
fn open_speaker_picker(hwnd: HWND, session: u32, speaker: String) {
    let Some(Some(current)) = with_ui(|ui| {
        ui.pipeline.as_ref()?;
        let t = ui.transcript.as_ref()?;
        Some(t.lock().unwrap().speaker_name(session, &speaker))
    }) else {
        return;
    };
    let spec = tag_picker::Spec::speaker(&format!("話者{speaker}"), &current);
    tag_picker::open(hwnd, spec, current, move |name| set_speaker_name(hwnd, session, &speaker, name));
}

fn set_speaker_name(hwnd: HWND, session: u32, speaker: &str, name: Option<String>) {
    with_ui(|ui| {
        let Some(t) = &ui.transcript else { return };
        t.lock().unwrap().set_speaker_name(session, speaker, name.clone());
        refresh_paras(ui);
        ui.message = match &name {
            Some(n) => format!("話者{speaker} → {n}"),
            None => format!("話者{speaker} の名前を外しました"),
        };
        ui.message_is_warn = false;
    });
    invalidate(hwnd);
}

/// クライアント座標 (x, y) にある話者ラベル
fn label_at(x: i32, y: i32) -> Option<(u32, String)> {
    with_ui(|ui| ui.label_hits.iter().find(|(r, _, _)| in_rect(r, x, y)).map(|(_, s, sp)| (*s, sp.clone()))).flatten()
}

fn set_label_hover(hwnd: HWND, v: Option<(u32, String)>) {
    let changed = with_ui(|ui| {
        let c = ui.label_hover != v;
        ui.label_hover = v;
        c
    })
    .unwrap_or(false);
    if changed {
        invalidate(hwnd);
    }
}

fn set_tag(hwnd: HWND, tag: String) {
    config::set_active_tag(Some(tag.clone()));
    with_ui(|ui| {
        let Some(t) = ui.transcript.clone() else { return };
        // そのタグの設定（保存先・辞書・要約・議事録）に切り替える。辞書の置き換えはさかのぼって効く
        // （辞書の用語は接続するときに送るので、接続済みなら次の記録から）
        apply_effective_settings(ui);
        let dict = config::load_dictionary_for(&ui.settings);
        let dir = ui.settings.output_dir();
        let path = {
            let mut t = t.lock().unwrap();
            t.move_to_dir(&dir);
            t.set_dictionary(dict);
            t.set_tag(Some(tag));
            t.path.clone()
        };
        refresh_paras(ui);
        ui.layouts.clear();
        ui.message = format!("記録先: {}", path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
        ui.message_is_warn = false;
        ui.last_path = Some(path);
    });
    invalidate(hwnd);
}

/// いまのタグの設定を重ねた設定を ui.settings に入れる（字幕の見た目は手元の値のまま）
fn apply_effective_settings(ui: &mut Ui) {
    let mut s = config::load_effective();
    s.font_size = ui.settings.font_size;
    s.opacity = ui.settings.opacity;
    ui.settings = s;
}

/// タグが決まった（または小窓を閉じた・時間切れ）ので、そのタグの設定で Soniox に接続させる
fn release_gate(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_GATE);
    }
    let Some(api_key) = secret::load_api_key() else { return };
    with_ui(|ui| {
        let Some(p) = &ui.pipeline else { return };
        if !p.waiting() {
            return;
        }
        let s = config::load_effective();
        let dict = config::load_dictionary_for(&s);
        p.release(SessionConfig { api_key, model: s.model.clone(), language_hints: s.language_hints.clone(), terms: dict.terms });
    });
    restart_summary_timer(hwnd);
    invalidate(hwnd);
}

/// タグの小窓が閉じた（tag_picker から呼ばれる）。接続を待っていれば始めさせる
pub fn tag_picker_closed() {
    let hwnd = caption_hwnd();
    if hwnd.0.is_null() {
        return;
    }
    let waiting = with_ui(|ui| ui.pipeline.as_ref().is_some_and(|p| p.waiting())).unwrap_or(false);
    if waiting {
        // 小窓のコールバック（set_tag）が終わってから接続させる
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_GATE);
            SetTimer(Some(hwnd), TIMER_GATE, 50, None);
        }
    }
}

/// 幅 max_w に収まらなければ、末尾を「…」にして省略する
pub fn fit_text(s: &str, max_w: i32, width_of: impl Fn(&str) -> i32) -> String {
    if max_w <= 0 {
        return String::new();
    }
    if width_of(s) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    // 収まる最長の長さを二分探索
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        if width_of(&cand) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return if width_of("…") <= max_w { "…".into() } else { String::new() };
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

fn text_out_fit(hdc: HDC, x: i32, y: i32, s: &str, c: COLORREF, max_w: i32) {
    let t = fit_text(s, max_w, |t| text_width(hdc, t));
    if !t.is_empty() {
        text_out(hdc, x, y, &t, c);
    }
}

#[cfg(test)]
mod tests {
    use super::fit_text;

    #[test]
    fn fits_or_ellipsizes() {
        let w = |s: &str| s.chars().count() as i32 * 10;
        assert_eq!(fit_text("記録先: abc.md", 200, w), "記録先: abc.md");
        assert_eq!(fit_text("記録先: abcdef.md", 60, w), "記録先:…");
        assert_eq!(fit_text("abcdef", 40, w), "abc…");
        assert_eq!(fit_text("abcdef", 5, w), "");
    }
}

/// 設定ウィンドウの「画面共有・録画に字幕を映さない」を切り替えた
pub fn set_capture_hidden(on: bool) {
    let hwnd = caption_hwnd();
    with_ui(|ui| {
        ui.hide_from_capture = on;
        let mut s = config::load();
        s.hide_from_capture = on;
        config::save(&s);
        ui.message = if on {
            "画面共有・録画に映さない: オン（相手の画面や録画に字幕は映りません）".into()
        } else {
            "画面共有・録画に映さない: オフ（画面共有や録画に字幕が映ります）".into()
        };
        ui.message_is_warn = !on;
    });
    // 環境変数で撮影を許しているとき（確認用）は、そちらを優先する
    let allow = std::env::var_os("LIVE_CAPTION_ALLOW_CAPTURE").is_some();
    CAPTURE_HIDDEN.store(on && !allow, Ordering::Relaxed);
    if !hwnd.0.is_null() {
        apply_capture_affinity(hwnd);
        invalidate(hwnd);
    }
    settings_ui::reapply_capture_affinity();
}

/// 「画面共有・録画に映さない」の設定をウィンドウに当てる（小窓は作るたびに呼ぶ）
pub fn apply_capture_affinity(hwnd: HWND) {
    let v = if CAPTURE_HIDDEN.load(Ordering::Relaxed) { WDA_EXCLUDEFROMCAPTURE_ } else { WDA_NONE_ };
    unsafe {
        if let Err(e) = SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(v)) {
            log(&format!("SetWindowDisplayAffinity に失敗: {e}"));
        }
    }
}

fn in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn set_close_hover(hwnd: HWND, on: bool) {
    let changed = with_ui(|ui| {
        let c = ui.close_hover != on;
        ui.close_hover = on;
        c
    })
    .unwrap_or(false);
    if changed {
        invalidate(hwnd);
    }
}

/// 左上の「－」: 字幕ウィンドウを隠す（記録は続く）
fn hide_caption(hwnd: HWND) {
    with_ui(|ui| ui.close_hover = false);
    show_window(hwnd, false);
}

// ---------------------------------------------------------------------------
// トピック要約

fn summary_interval_ms(ui: &Ui) -> u32 {
    ui.settings.summary_interval_min.clamp(1, 60) * 60_000
}

fn minutes_until(t: Option<std::time::Instant>) -> u64 {
    t.map(|t| t.saturating_duration_since(std::time::Instant::now()).as_secs().div_ceil(60)).unwrap_or(0).max(1)
}

/// 記録の開始時・設定の変更時に、自動要約のタイマーを掛け直す
fn restart_summary_timer(hwnd: HWND) {
    let iv = with_ui(|ui| {
        if ui.pipeline.is_none() || !ui.settings.summary_enabled {
            ui.summary.next_at = None;
            return None;
        }
        let iv = summary_interval_ms(ui);
        ui.summary.next_at = Some(std::time::Instant::now() + std::time::Duration::from_millis(iv as u64));
        Some(iv)
    })
    .flatten();
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_SUMMARY);
        if let Some(iv) = iv {
            SetTimer(Some(hwnd), TIMER_SUMMARY, iv, None);
        }
    }
}

/// 消す相槌の一覧（オフなら空）
fn fillers_of(s: &config::Settings) -> Vec<String> {
    if s.filler_removal { s.fillers.clone() } else { Vec::new() }
}

/// 設定ウィンドウで保存されたとき（要約・マイク・保存先・辞書の設定を読み直す）
pub fn settings_saved() {
    let hwnd = caption_hwnd();
    if hwnd.0.is_null() {
        return;
    }
    with_ui(|ui| {
        let s = config::load_effective();
        ui.settings.summary_enabled = s.summary_enabled;
        ui.settings.summary_model = s.summary_model;
        ui.settings.summary_interval_min = s.summary_interval_min;
        ui.settings.mic_device_id = s.mic_device_id;
        ui.settings.output_dir = s.output_dir;
        ui.settings.dictionary_path = s.dictionary_path;
        ui.settings.use_dictionary = s.use_dictionary;
        ui.settings.filler_removal = s.filler_removal;
        ui.settings.fillers = s.fillers;
        ui.summary.error = None;
        // 相槌の一覧を記録中の文字起こしにも反映する
        if let Some(t) = &ui.transcript {
            t.lock().unwrap().set_fillers(fillers_of(&ui.settings));
        }
        refresh_paras(ui);
        ui.layouts.clear();
    });
    restart_summary_timer(hwnd);
    invalidate(hwnd);
}

/// 要約を 1 回走らせる（別スレッド）。force でなければ、前回から発言が増えたときだけ
fn run_summary(hwnd: HWND, force: bool) {
    let job = with_ui(|ui| {
        if ui.pipeline.as_ref().is_none_or(|p| p.stopping()) {
            return None;
        }
        if !force {
            // 次の予定を進める（表示用）
            ui.summary.next_at = Some(std::time::Instant::now() + std::time::Duration::from_millis(summary_interval_ms(ui) as u64));
        }
        if ui.summary.busy || (!force && !ui.settings.summary_enabled) {
            return None;
        }
        let Some(key) = openrouter::load_key() else {
            ui.summary.error = Some("APIキーが未設定です".into());
            return None;
        };
        let t = ui.transcript.as_ref()?;
        let (text, chars) = {
            let t = t.lock().unwrap();
            (t.recent_text(SUMMARY_WINDOW_MS, SUMMARY_MAX_CHARS), t.final_chars())
        };
        if text.trim().is_empty() || (!force && chars == ui.summary.last_chars) {
            return None;
        }
        ui.summary.busy = true;
        ui.summary.last_chars = chars;
        Some((key, ui.settings.summary_model.clone(), text, ui.summary.latest.clone(), ui.rec_gen))
    })
    .flatten();
    invalidate(hwnd);
    let Some((key, model, text, prev, gen)) = job else { return };
    let raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let r = openrouter::summarize(&key, &model, &text, prev.as_ref());
        drop(key);
        if let Err(e) = &r {
            log(&format!("トピック要約に失敗: {e}"));
        }
        SUMMARY_INBOX.lock().unwrap().push((gen, r));
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_APP_SUMMARY, WPARAM(0), LPARAM(0));
        }
    });
}

/// トレイの通知を出す。target はクリックしたときに開くファイル
fn notify(hwnd: HWND, msg: &str, target: Option<PathBuf>) {
    with_ui(|ui| ui.balloon_target = target);
    tray::balloon(hwnd, "Live Caption", msg);
}

/// 文字起こしのファイルから議事録を作る（別スレッド）。終わったら WM_APP_MINUTES で知らせる
fn start_minutes(hwnd: HWND, transcript: PathBuf) {
    with_ui(|ui| ui.minutes_busy += 1);
    let raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let r = minutes::generate(&transcript);
        if let Err(e) = &r {
            log(&format!("議事録の作成に失敗: {e}"));
        }
        MINUTES_INBOX.lock().unwrap().push((transcript, r));
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_APP_MINUTES, WPARAM(0), LPARAM(0));
        }
    });
}

fn handle_minutes_results(hwnd: HWND) {
    let results: Vec<(PathBuf, Result<PathBuf, String>)> = std::mem::take(&mut *MINUTES_INBOX.lock().unwrap());
    for (transcript, r) in results {
        let name = transcript.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        with_ui(|ui| ui.minutes_busy = ui.minutes_busy.saturating_sub(1));
        match r {
            Ok(p) => {
                let out = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                with_ui(|ui| ui.last_minutes = Some(p.clone()));
                notify(hwnd, &format!("議事録を作成しました: {out}（クリックで開く）"), Some(p));
            }
            Err(e) => notify(hwnd, &format!("議事録を作れませんでした（{name}）: {e}"), Some(transcript)),
        }
    }
    refresh_tray(hwnd);
}

fn handle_summary_results(hwnd: HWND) {
    let results: Vec<(u64, Result<Summary, String>)> = std::mem::take(&mut *SUMMARY_INBOX.lock().unwrap());
    with_ui(|ui| {
        for (gen, r) in results {
            if gen != ui.rec_gen {
                continue; // 前の記録の結果
            }
            ui.summary.busy = false;
            match r {
                Ok(s) => {
                    ui.summary.latest = Some(s);
                    ui.summary.at = crate::util::now_local().time().chars().take(5).collect();
                    ui.summary.error = None;
                }
                Err(e) => ui.summary.error = Some(e),
            }
        }
    });
    invalidate(hwnd);
}

/// トピックの行を押した: キーが無ければ設定を開く。要約があれば開閉、まだ無ければ今すぐ要約
fn click_topic(hwnd: HWND) {
    if openrouter::load_key().is_none() {
        settings_ui::open(hwnd, Page::Summary);
        return;
    }
    let has = with_ui(|ui| {
        if ui.summary.latest.is_some() {
            ui.summary.expanded = !ui.summary.expanded;
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if has {
        invalidate(hwnd);
    } else {
        run_summary(hwnd, true);
    }
}

/// トピックの行（と、開いていれば要約文）を描き、区切り線の下端の y を返す
fn paint_topic(hdc: HDC, ui: &mut Ui, w: i32, pad: i32, top: i32, k: f32) -> i32 {
    let px = |v: f32| (v * k).round() as i32;
    let row_h = px(24.0);
    let tf = font(px(13.5), 600);
    let sf = font(px(12.5), 400);
    let of = unsafe { SelectObject(hdc, tf.into()) };
    let ty = top + px(3.0);
    let has_key = openrouter::load_key().is_some();

    // 右端: 更新時刻・状態
    let (right, right_c) = {
        let s = &ui.summary;
        if s.busy {
            ("要約中…".to_string(), DIM)
        } else if s.latest.is_some() && s.error.is_some() {
            ("更新に失敗".to_string(), WARN)
        } else if !s.at.is_empty() {
            (format!("{} 更新 · 次はあと{}分", s.at, minutes_until(s.next_at)), DIM)
        } else {
            (String::new(), DIM)
        }
    };
    unsafe { SelectObject(hdc, sf.into()) };
    let rw = if right.is_empty() { 0 } else { text_width(hdc, &right) };
    if rw > 0 {
        text_out(hdc, w - pad - rw, ty + px(1.0), &right, right_c);
    }
    unsafe { SelectObject(hdc, tf.into()) };
    let max_left = w - pad * 2 - rw - px(16.0);

    let (left, color): (String, COLORREF) = {
        let s = &ui.summary;
        match (&s.latest, has_key) {
            (_, false) => ("トピック要約: OpenRouter の APIキーが未設定です — クリックして設定".into(), ACCENT),
            (Some(l), _) => (format!("{} {}", if s.expanded { "▾" } else { "▸" }, l.topic), FG),
            (None, _) if s.busy => ("トピックを要約しています…".into(), DIM),
            (None, _) if s.error.is_some() => (format!("要約に失敗: {}（クリックで再試行）", s.error.as_deref().unwrap_or("")), WARN),
            (None, _) => (format!("トピック: あと{}分で自動要約（クリックで今すぐ）", minutes_until(s.next_at)), DIM),
        }
    };
    let shown = fit_text(&left, max_left, |t| text_width(hdc, t));
    let lw = text_out(hdc, pad, ty, &shown, color);
    ui.summary.rect = RECT { left: pad - px(4.0), top, right: pad + lw + px(6.0), bottom: top + row_h };
    let mut bottom = top + row_h;

    // 要約文（開いているときだけ）
    let lines: Vec<String> = match (ui.summary.expanded, &ui.summary.latest) {
        (true, Some(l)) => l.lines.clone(),
        _ => Vec::new(),
    };
    if !lines.is_empty() {
        unsafe { SelectObject(hdc, sf.into()) };
        let mut tm = TEXTMETRICW::default();
        unsafe {
            let _ = GetTextMetricsW(hdc, &mut tm);
        }
        let lh = tm.tmHeight + px(2.0);
        let indent = pad + px(14.0);
        let width = (w - indent - pad - px(12.0)).max(px(80.0));
        // 字幕本文の文字幅キャッシュと混ざらないよう負のキーを使う
        let font_key = -px(12.5);
        let mut y = bottom + px(1.0);
        let mut count = 0;
        'outer: for line in &lines {
            let rows = wrap(hdc, &mut ui.widths, &[(line.as_str(), true)], width, font_key);
            for (i, row) in rows.iter().enumerate() {
                if count >= 8 {
                    break 'outer;
                }
                let text: String = row.iter().map(|c| c.0).collect();
                if i == 0 {
                    text_out(hdc, indent, y, "・", DIM);
                }
                text_out(hdc, indent + px(12.0), y, &text, FG_PENDING);
                y += lh;
                count += 1;
            }
        }
        bottom = y + px(2.0);
        ui.summary.rect.bottom = bottom;
        ui.summary.rect.right = w - pad;
    }
    unsafe {
        SelectObject(hdc, of);
        let _ = DeleteObject(tf.into());
        let _ = DeleteObject(sf.into());
    }
    fill(hdc, pad, bottom + px(2.0), w - pad, bottom + px(3.0), DIVIDER);
    bottom + px(3.0)
}

// ---------------------------------------------------------------------------
// 記録中の辞書の更新

/// 共有辞書が書き換わった（置き換え辞書に追加した）。いまの記録に読み直して、これまでの字幕と書き出しにも反映する
pub fn dictionary_changed() {
    let hwnd = caption_hwnd();
    with_ui(|ui| {
        let Some(t) = &ui.transcript else { return };
        let dict = if ui.settings.use_dictionary { config::load_dictionary() } else { Default::default() };
        t.lock().unwrap().set_dictionary(dict);
        refresh_paras(ui);
        // 段落の中身が変わるので折り返しを作り直す
        ui.layouts.clear();
    });
    if !hwnd.0.is_null() {
        invalidate(hwnd);
    }
}

/// いまの記録の字幕に word が何箇所あるか（記録していなければ None）
pub fn count_in_current(word: &str) -> Option<usize> {
    with_ui(|ui| ui.transcript.as_ref().map(|t| t.lock().unwrap().count_in_display(word))).flatten()
}
