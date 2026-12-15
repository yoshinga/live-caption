//! 辞書に足す小窓。上のタブで「用語」と「置き換え」を切り替える。
//!
//! 用語（固有名詞・専門用語を Soniox に教える）
//! - 用語を打って Enter で追加。窓は開いたままなので、続けて次の用語を打てる
//! - カテゴリはチップから選ぶ（Tab / Shift+Tab で切り替え、クリックも可）。前回のカテゴリを覚えておく
//! - 打っている間に「登録済みか」と「似た用語」を出して重複を防ぐ
//! - Soniox には記録の開始時に送るので、記録中に足した用語は次の記録から効く
//!
//! 置き換え（聞き間違いを直す）
//! - 「誤」と「正」の 2 つの欄。Tab で欄を移り、Enter で追加（「正」が空なら「正」の欄へ移る）
//! - 「誤」は「、」区切りで複数書ける。同じ「正」の項目があればそこへまとめる
//! - 記録中なら、追加したその場で、これからの字幕にも、これまでの字幕と書き出しにも反映する
//!
//! Esc か、ほかをクリックすると閉じる

use std::cell::RefCell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::dict_file::{self, AddResult, DictFile, RepResult};
use crate::util::wide;

const CLASS: PCWSTR = w!("LiveCaptionDictAdd");
const ID_EDIT: i32 = 301;
const ID_EDIT_TO: i32 = 302;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const BG: COLORREF = rgb(36, 37, 44);
const EDIT_BG: COLORREF = rgb(50, 52, 62);
const FG: COLORREF = rgb(236, 237, 242);
const DIM: COLORREF = rgb(140, 143, 158);
const OK: COLORREF = rgb(112, 214, 150);
const WARN: COLORREF = rgb(240, 184, 82);
const CHIP: COLORREF = rgb(48, 50, 60);
const CHIP_SEL: COLORREF = rgb(56, 84, 140);
const BORDER: COLORREF = rgb(80, 84, 100);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Term,
    Replace,
}

// レイアウト（96dpi 換算）
const W: f32 = 440.0;
const PAD: f32 = 12.0;
const TITLE_Y: f32 = 10.0;
const TABS_Y: f32 = 32.0;
const TAB_H: f32 = 26.0;
const EDIT_H: f32 = 32.0;
const CHIP_H: f32 = 26.0;
const CHIP_GAP: f32 = 6.0;
/// 置き換えモードの「誤」「正」の見出しの幅
const LABEL_W: f32 = 30.0;

struct Lay {
    edit_y: f32,
    edit2_y: f32,
    status_y: f32,
    info_y: f32,
    cat_label_y: f32,
    chips_y: f32,
}

fn lay(mode: Mode) -> Lay {
    let edit_y = TABS_Y + TAB_H + 10.0;
    let edit2_y = edit_y + EDIT_H + 6.0;
    let status_y = match mode {
        Mode::Term => edit_y + EDIT_H + 8.0,
        Mode::Replace => edit2_y + EDIT_H + 8.0,
    };
    Lay { edit_y, edit2_y, status_y, info_y: status_y + 22.0, cat_label_y: status_y + 50.0, chips_y: status_y + 72.0 }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// 前回選んだカテゴリ（空 = 未分類）
    static LAST_CAT: RefCell<String> = const { RefCell::new(String::new()) };
}

struct State {
    hwnd: HWND,
    mode: Mode,
    /// 用語 / 置き換えの「誤」
    edit: HWND,
    /// 置き換えの「正」
    edit_to: HWND,
    file: DictFile,
    /// 先頭は "" = 未分類
    cats: Vec<String>,
    sel_cat: usize,
    chip_rects: Vec<RECT>,
    tab_rects: [RECT; 2],
    flash: String,
    flash_ok: bool,
    recording: bool,
    font: HFONT,
    small: HFONT,
    edit_brush: HBRUSH,
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn scale(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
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

fn text_width(hdc: HDC, s: &str) -> i32 {
    let ws: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE::default();
    unsafe {
        let _ = GetTextExtentPoint32W(hdc, &ws, &mut sz);
    }
    sz.cx
}

fn cat_label(c: &str) -> &str {
    if c.is_empty() { "未分類" } else { c }
}

/// カテゴリのチップを幅に合わせて折り返して並べる
fn layout_chips(hdc: HDC, cats: &[String], k: f32, chips_y: f32) -> (Vec<RECT>, i32) {
    let px = |v: f32| (v * k).round() as i32;
    let (left, right) = (px(PAD), px(W - PAD));
    let mut rects = Vec::new();
    let (mut x, mut y) = (left, px(chips_y));
    for c in cats {
        let w = text_width(hdc, cat_label(c)) + px(20.0);
        if x + w > right && x > left {
            x = left;
            y += px(CHIP_H + CHIP_GAP);
        }
        rects.push(RECT { left: x, top: y, right: x + w, bottom: y + px(CHIP_H) });
        x += w + px(CHIP_GAP);
    }
    let bottom = rects.last().map_or(px(chips_y), |r| r.bottom);
    (rects, bottom)
}

fn tab_rects(k: f32) -> [RECT; 2] {
    let px = |v: f32| (v * k).round() as i32;
    let (t, b) = (px(TABS_Y), px(TABS_Y + TAB_H));
    let w = px(150.0);
    let l = px(PAD);
    [RECT { left: l, top: t, right: l + w, bottom: b }, RECT { left: l + w + px(6.0), top: t, right: l + w * 2 + px(6.0), bottom: b }]
}

pub fn close() {
    if let Some(h) = with(|s| s.hwnd) {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

/// チップの位置とウィンドウの高さを、モードに合わせて計算する
fn measure(small: HFONT, cats: &[String], k: f32, mode: Mode) -> (Vec<RECT>, i32) {
    unsafe {
        let sdc = GetDC(None);
        let old = SelectObject(sdc, small.into());
        let (rects, bottom) = layout_chips(sdc, cats, k, lay(mode).chips_y);
        SelectObject(sdc, old);
        ReleaseDC(None, sdc);
        (rects, bottom + (60.0 * k) as i32)
    }
}

/// 開く。recording なら、用語は「次の記録から」、置き換えは「いまの記録にも反映」と案内する
pub fn open(anchor: HWND, recording: bool, mode: Mode) {
    close();
    let file = match dict_file::read() {
        Ok(f) => f,
        Err(e) => {
            crate::util::log(&e);
            DictFile::default()
        }
    };
    let mut cats = vec![String::new()];
    cats.extend(dict_file::categories(&file));
    let last = LAST_CAT.with(|c| c.borrow().clone());
    let sel_cat = cats.iter().position(|c| *c == last).unwrap_or(0);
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
        let k = scale(anchor);
        let px = |v: f32| (v * k).round() as i32;
        let f = font(px(15.0), 400);
        let small = font(px(12.5), 400);
        let (chip_rects, h) = measure(small, &cats, k, mode);

        // 字幕ウィンドウの上（入らなければ下）、無ければ画面中央
        let mut arc = RECT::default();
        let (x, y) = if !anchor.0.is_null() && GetWindowRect(anchor, &mut arc).is_ok() && IsWindowVisible(anchor).as_bool() {
            let y = if arc.top - h - px(8.0) >= 0 { arc.top - h - px(8.0) } else { arc.bottom + px(8.0) };
            (arc.right - px(W) - px(12.0), y)
        } else {
            let mut work = RECT::default();
            let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
            ((work.left + work.right - px(W)) / 2, (work.top + work.bottom - h) / 2)
        };
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            w!("辞書に追加"),
            WS_POPUP | WS_VISIBLE,
            x.max(0),
            y.max(0),
            px(W),
            h,
            if anchor.0.is_null() { None } else { Some(anchor) },
            None,
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        crate::ui::apply_capture_affinity(hwnd);
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, std::mem::size_of_val(&pref) as u32);
        let border = BORDER;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, std::mem::size_of::<COLORREF>() as u32);

        let make_edit = |id: i32| {
            let e = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU(id as isize as *mut _)),
                Some(hinst),
                None,
            )
            .unwrap_or_default();
            SendMessageW(e, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            let _ = SetWindowSubclass(e, Some(edit_proc), 1, 0);
            e
        };
        let edit = make_edit(ID_EDIT);
        let edit_to = make_edit(ID_EDIT_TO);

        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                mode,
                edit,
                edit_to,
                file,
                cats,
                sel_cat,
                chip_rects,
                tab_rects: tab_rects(k),
                flash: String::new(),
                flash_ok: true,
                recording,
                font: f,
                small,
                edit_brush: CreateSolidBrush(EDIT_BG),
            })
        });
        place_edits();
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
    }
}

/// 入力欄をモードに合わせて並べ直す（案内文も変える）
fn place_edits() {
    let Some((hwnd, mode, edit, edit_to)) = with(|s| (s.hwnd, s.mode, s.edit, s.edit_to)) else { return };
    let k = scale(hwnd);
    let px = |v: f32| (v * k).round() as i32;
    let l = lay(mode);
    unsafe {
        match mode {
            Mode::Term => {
                let _ = SetWindowPos(edit, None, px(PAD + 8.0), px(l.edit_y + 6.0), px(W - PAD * 2.0 - 16.0), px(EDIT_H - 10.0), SWP_NOZORDER | SWP_SHOWWINDOW);
                let _ = ShowWindow(edit_to, SW_HIDE);
                let cue = wide("用語を入力（例: サンプル商事、Claude Code）");
                SendMessageW(edit, 0x1501 /* EM_SETCUEBANNER */, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize)));
            }
            Mode::Replace => {
                let x = px(PAD + LABEL_W + 8.0);
                let w = px(W - PAD * 2.0 - LABEL_W - 16.0);
                let _ = SetWindowPos(edit, None, x, px(l.edit_y + 6.0), w, px(EDIT_H - 10.0), SWP_NOZORDER | SWP_SHOWWINDOW);
                let _ = SetWindowPos(edit_to, None, x, px(l.edit2_y + 6.0), w, px(EDIT_H - 10.0), SWP_NOZORDER | SWP_SHOWWINDOW);
                let cue = wide("聞き間違えた言葉（「、」区切りで複数可）");
                SendMessageW(edit, 0x1501, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize)));
                let cue2 = wide("直したい言葉");
                SendMessageW(edit_to, 0x1501, Some(WPARAM(1)), Some(LPARAM(cue2.as_ptr() as isize)));
            }
        }
    }
}

fn set_mode(mode: Mode) {
    let Some((hwnd, small, cats, changed)) = with(|s| {
        let changed = s.mode != mode;
        s.mode = mode;
        s.flash.clear();
        (s.hwnd, s.small, s.cats.clone(), changed)
    }) else {
        return;
    };
    if !changed {
        return;
    }
    let k = scale(hwnd);
    let (rects, h) = measure(small, &cats, k, mode);
    with(|s| s.chip_rects = rects);
    unsafe {
        let mut rc = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rc);
        // 下端を動かさず上に伸ばす（字幕ウィンドウの上に出していることが多いので）
        let top = (rc.bottom - h).max(0);
        let _ = SetWindowPos(hwnd, None, rc.left, top, rc.right - rc.left, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
    place_edits();
    if let Some(e) = with(|s| s.edit) {
        unsafe {
            let _ = SetFocus(Some(e));
        }
    }
    repaint();
}

fn edit_text(edit: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(edit);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(edit, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

fn repaint() {
    if let Some(h) = with(|s| s.hwnd) {
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

fn select_cat(i: usize) {
    with(|s| {
        if !s.cats.is_empty() {
            s.sel_cat = i % s.cats.len();
            let c = s.cats[s.sel_cat].clone();
            LAST_CAT.with(|l| *l.borrow_mut() = c);
        }
    });
    repaint();
}

fn submit() {
    match with(|s| s.mode) {
        Some(Mode::Term) => submit_term(),
        Some(Mode::Replace) => submit_replace(),
        None => {}
    }
}

fn submit_term() {
    let Some((edit, term, cat, recording)) = with(|s| (s.edit, edit_text(s.edit), s.cats[s.sel_cat].clone(), s.recording)) else { return };
    let term = term.trim().to_string();
    if term.is_empty() {
        return;
    }
    let later = if recording { "（いまの記録には効かず、次の記録から Soniox に送られます）" } else { "" };
    let (msg, ok) = match dict_file::add_term(&term, &cat) {
        Ok(AddResult::Added) => (format!("追加しました: {term}（{}）{later}", cat_label(&cat)), true),
        Ok(AddResult::Exists { reenabled: true, .. }) => (format!("無効になっていた「{term}」を有効に戻しました{later}"), true),
        Ok(AddResult::Exists { category, .. }) => (format!("「{term}」は登録済みです（{}）", cat_label(&category)), false),
        Err(e) => (e, false),
    };
    // 先に入力欄を空にする（空にしたときの EN_CHANGE で結果表示が消えないように）
    if ok {
        unsafe {
            let _ = SetWindowTextW(edit, w!(""));
        }
    }
    finish_submit(msg, ok);
}

fn submit_replace() {
    let Some((edit, edit_to, from_raw, to, cat)) = with(|s| (s.edit, s.edit_to, edit_text(s.edit), edit_text(s.edit_to), s.cats[s.sel_cat].clone())) else { return };
    let froms = dict_file::split_froms(&from_raw);
    let to = to.trim().to_string();
    if froms.is_empty() {
        unsafe {
            let _ = SetFocus(Some(edit));
        }
        return;
    }
    if to.is_empty() {
        // 「誤」だけ打って Enter したら「正」の欄へ
        unsafe {
            let _ = SetFocus(Some(edit_to));
        }
        return;
    }
    // 置き換わる前に、いまの記録に何箇所あるか数えておく
    let hits: Option<usize> = froms.iter().map(|f| crate::ui::count_in_current(f)).sum();
    let joined = froms.join("、");
    let result = dict_file::add_replacement(&froms, &to, &cat);
    let applied = matches!(result, Ok(RepResult::Added | RepResult::Merged | RepResult::Moved { .. } | RepResult::Exists { reenabled: true }));
    if applied {
        crate::ui::dictionary_changed();
    }
    let now = match hits {
        Some(0) => "（いまの記録にはまだ出てきていません。これから出たら置き換えます）".to_string(),
        Some(n) => format!("（いまの記録の {n} 箇所を置き換えました）"),
        None => String::new(),
    };
    let (msg, ok) = match result {
        Ok(RepResult::Added) => (format!("追加しました: {joined} → {to}{now}"), true),
        Ok(RepResult::Merged) => (format!("「{to}」の置き換えに {joined} を足しました{now}"), true),
        Ok(RepResult::Moved { old_to }) => (format!("「{old_to}」から付け替えました: {joined} → {to}{now}"), true),
        Ok(RepResult::Exists { reenabled: true }) => (format!("無効になっていた {joined} → {to} を有効に戻しました{now}"), true),
        Ok(RepResult::Exists { reenabled: false }) => (format!("{joined} → {to} は登録済みです"), false),
        Err(e) => (e, false),
    };
    if ok {
        unsafe {
            let _ = SetWindowTextW(edit, w!(""));
            let _ = SetWindowTextW(edit_to, w!(""));
            let _ = SetFocus(Some(edit));
        }
    }
    finish_submit(msg, ok);
}

fn finish_submit(msg: String, ok: bool) {
    let fresh = dict_file::read().ok();
    with(|s| {
        s.flash = msg;
        s.flash_ok = ok;
        if let Some(f) = fresh {
            s.file = f;
        }
    });
    repaint();
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
            VK_RETURN => {
                submit();
                return LRESULT(0);
            }
            VK_ESCAPE => {
                close();
                return LRESULT(0);
            }
            VK_TAB => {
                let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                if let Some((mode, sel, n, edit, edit_to)) = with(|s| (s.mode, s.sel_cat, s.cats.len(), s.edit, s.edit_to)) {
                    if ctrl {
                        // Ctrl+Tab でモード切り替え
                        set_mode(if mode == Mode::Term { Mode::Replace } else { Mode::Term });
                    } else if mode == Mode::Replace {
                        // 置き換えでは Tab で「誤」⇔「正」
                        let _ = SetFocus(Some(if hwnd == edit { edit_to } else { edit }));
                    } else {
                        select_cat(if back { (sel + n - 1) % n } else { (sel + 1) % n });
                    }
                }
                return LRESULT(0);
            }
            _ => {}
        },
        WM_CHAR if matches!(wp.0 as u32, 0x0D | 0x1B | 0x09) => return LRESULT(0),
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

/// 置き換えモードの状態行と、その下の情報行
fn replace_status(s: &State) -> ((String, COLORREF), (String, COLORREF)) {
    let froms = dict_file::split_froms(&edit_text(s.edit));
    let to = edit_text(s.edit_to).trim().to_string();
    if froms.is_empty() {
        let info = if s.recording {
            "記録中なので、追加するとこれまでの字幕と書き出しにもすぐ反映します"
        } else {
            "記録中に追加すると、これまでの字幕にもさかのぼって反映します"
        };
        return (("「誤」と「正」を入れて Enter（Tab で欄を移動・Esc で閉じる）".into(), DIM), (info.into(), DIM));
    }
    let to_show = if to.is_empty() { "…".to_string() } else { to.clone() };
    // 既に登録されている「誤」があれば知らせる
    let mut status = (format!("＋ {} → {to_show}  を「{}」に追加 — Enter", froms.join("、"), cat_label(&s.cats[s.sel_cat])), OK);
    for f in &froms {
        if let Some(r) = dict_file::find_rep(&s.file, f) {
            status = if r.to == to {
                (format!("✓ {f} → {} は登録済み{}", r.to, if r.disabled { "（無効 — Enter で有効に戻す）" } else { "" }), WARN)
            } else {
                (format!("「{f}」は今「{}」に置き換えています{}", r.to, if to.is_empty() { "" } else { " — Enter で付け替え" }), WARN)
            };
            break;
        }
    }
    let hits: Option<usize> = froms.iter().map(|f| crate::ui::count_in_current(f)).sum();
    let info = match hits {
        Some(0) => ("いまの記録にはまだ出てきていません".to_string(), DIM),
        Some(n) => (format!("いまの記録で {n} 箇所が置き換わります"), OK),
        None => ("記録中なら、これまでの字幕にもさかのぼって反映します".to_string(), DIM),
    };
    (status, info)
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
        let old = SelectObject(hdc, bmp.into());
        let fill = |l: i32, t: i32, r: i32, b: i32, c: COLORREF| {
            let br = CreateSolidBrush(c);
            FillRect(hdc, &RECT { left: l, top: t, right: r, bottom: b }, br);
            let _ = DeleteObject(br.into());
        };
        let round = |l: i32, t: i32, r: i32, b: i32, rad: i32, c: COLORREF| {
            let br = CreateSolidBrush(c);
            let pen = CreatePen(PS_SOLID, 1, c);
            let ob = SelectObject(hdc, br.into());
            let op = SelectObject(hdc, pen.into());
            let _ = RoundRect(hdc, l, t, r, b, rad, rad);
            SelectObject(hdc, ob);
            SelectObject(hdc, op);
            let _ = DeleteObject(br.into());
            let _ = DeleteObject(pen.into());
        };
        let text = |x: i32, y: i32, s: &str, c: COLORREF, max_w: i32| {
            let t = crate::ui::fit_text(s, max_w, |t| text_width(hdc, t));
            let ws: Vec<u16> = t.encode_utf16().collect();
            SetTextColor(hdc, c);
            let _ = TextOutW(hdc, x, y, &ws);
        };
        fill(0, 0, w, h, BG);
        SetBkMode(hdc, TRANSPARENT);
        with(|s| {
            let pad = px(PAD);
            let tw = w - pad * 2;
            let l = lay(s.mode);
            SelectObject(hdc, s.small.into());
            let title = match s.mode {
                Mode::Term => "辞書に追加 — 固有名詞・専門用語を Soniox に教える",
                Mode::Replace => "辞書に追加 — 聞き間違いを、決まった言葉に直す",
            };
            text(pad + px(2.0), px(TITLE_Y), title, DIM, tw);

            // モードのタブ
            for (i, (r, label, m)) in [(s.tab_rects[0], "用語", Mode::Term), (s.tab_rects[1], "置き換え", Mode::Replace)].into_iter().enumerate() {
                let sel = s.mode == m;
                round(r.left, r.top, r.right, r.bottom, px(TAB_H), if sel { CHIP_SEL } else { CHIP });
                let lw = text_width(hdc, label);
                text((r.left + r.right - lw) / 2, r.top + px(5.0), label, if sel { FG } else { DIM }, r.right - r.left);
                if i == 1 {
                    text(r.right + px(10.0), r.top + px(5.0), "Ctrl+Tab で切り替え", DIM, w - pad - r.right - px(10.0));
                }
            }

            // 入力欄の背景
            round(pad, px(l.edit_y), w - pad, px(l.edit_y + EDIT_H), px(10.0), EDIT_BG);
            if s.mode == Mode::Replace {
                round(pad, px(l.edit2_y), w - pad, px(l.edit2_y + EDIT_H), px(10.0), EDIT_BG);
                text(pad + px(10.0), px(l.edit_y + 8.0), "誤", WARN, px(LABEL_W));
                text(pad + px(10.0), px(l.edit2_y + 8.0), "正", OK, px(LABEL_W));
            }

            // 入力中の状態
            let ((status, color), (info, info_c)) = match s.mode {
                Mode::Term => {
                    let term = edit_text(s.edit);
                    let term = term.trim();
                    let st = if term.is_empty() {
                        ("Enter で追加（続けて入力できます）・Esc で閉じる".to_string(), DIM)
                    } else if let Some(e) = dict_file::find(&s.file, term) {
                        if e.disabled {
                            (format!("「{}」は登録済み（無効）— Enter で有効に戻す", e.term), WARN)
                        } else {
                            (format!("✓「{}」は登録済み（{}）", e.term, cat_label(&e.category)), WARN)
                        }
                    } else {
                        (format!("＋ 新しい用語「{term}」を「{}」に追加 — Enter", cat_label(&s.cats[s.sel_cat])), OK)
                    };
                    let sim = dict_file::similar(&s.file, term, 6);
                    let info = if sim.is_empty() {
                        (String::new(), DIM)
                    } else {
                        let names: Vec<String> = sim.iter().map(|e| e.term.clone()).collect();
                        (format!("似た用語: {}", names.join("、")), DIM)
                    };
                    (st, info)
                }
                Mode::Replace => replace_status(s),
            };
            text(pad + px(2.0), px(l.status_y), &status, color, tw);
            if !info.is_empty() {
                text(pad + px(2.0), px(l.info_y), &info, info_c, tw);
            }

            let cat_hint = match s.mode {
                Mode::Term => "カテゴリ（Tab で切り替え・クリックで選択）",
                Mode::Replace => "カテゴリ（クリックで選択）",
            };
            text(pad + px(2.0), px(l.cat_label_y), cat_hint, DIM, tw);
            for (i, r) in s.chip_rects.iter().enumerate() {
                let sel = i == s.sel_cat;
                round(r.left, r.top, r.right, r.bottom, px(CHIP_H), if sel { CHIP_SEL } else { CHIP });
                text(r.left + px(10.0), r.top + px(4.0), cat_label(&s.cats[i]), if sel { FG } else { DIM }, r.right - r.left);
            }
            if !s.flash.is_empty() {
                let y = s.chip_rects.last().map_or(px(l.chips_y), |r| r.bottom) + px(12.0);
                text(pad + px(2.0), y, &s.flash, if s.flash_ok { OK } else { WARN }, tw);
            }
        });
        let _ = BitBlt(hdc_win, 0, 0, w, h, Some(hdc), 0, 0, SRCCOPY);
        SelectObject(hdc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(hdc);
    }
}

fn in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as i32;
            if (id == ID_EDIT || id == ID_EDIT_TO) && ((wp.0 >> 16) & 0xFFFF) as u32 == 0x0300 {
                // 入力が変わったら前回の結果表示は消す
                with(|s| s.flash.clear());
                repaint();
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wp.0 as *mut _);
            SetTextColor(hdc, FG);
            SetBkColor(hdc, EDIT_BG);
            LRESULT(with(|s| s.edit_brush.0 as isize).unwrap_or(0))
        }
        WM_LBUTTONUP => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let tab = with(|s| s.tab_rects.iter().position(|r| in_rect(r, x, y))).flatten();
            match tab {
                Some(0) => set_mode(Mode::Term),
                Some(_) => set_mode(Mode::Replace),
                None => {
                    let hit = with(|s| s.chip_rects.iter().position(|r| in_rect(r, x, y))).flatten();
                    if let Some(i) = hit {
                        select_cat(i);
                    }
                }
            }
            // 置き換えで「正」を打っている途中にチップを押しても、その欄に戻る
            let focus = GetFocus();
            if let Some((e, e2)) = with(|s| (s.edit, s.edit_to)) {
                if focus != e && focus != e2 {
                    let _ = SetFocus(Some(e));
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            } else if let Some(e) = with(|s| s.edit) {
                let _ = SetFocus(Some(e));
            }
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
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let old = STATE.with(|s| s.borrow_mut().take());
            if let Some(s) = old {
                let _ = DeleteObject(s.font.into());
                let _ = DeleteObject(s.small.into());
                let _ = DeleteObject(s.edit_brush.into());
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
