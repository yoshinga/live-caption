//! 記録に付けるタグ・話者の名前を選ぶ小窓（どちらも同じ作り。違いは Spec で渡す）。
//!
//! - 開くと入力欄にフォーカスがあり、打つとその場で絞り込む（大文字小文字を区別しない部分一致）
//! - ↑↓ で選び Enter で決定。クリックでも決定できる
//! - 一致するタグが無ければ「＋ 新しいタグ「…」を追加」が選ばれた状態になり、Enter だけで追加して付けられる
//! - 一覧は名前順（大文字小文字を区別しない）。右クリックでタグを削除できる
//! - Esc か、ほかのウィンドウをクリックすると閉じる（タグは「あとで」字幕の状態行から付けられる）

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

use crate::config;
use crate::util::wide;

const CLASS: PCWSTR = w!("LiveCaptionTagPicker");
const ID_EDIT: i32 = 201;
const MAX_ROWS: usize = 12;
const MENU_DELETE: usize = 1;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const BG: COLORREF = rgb(36, 37, 44);
const EDIT_BG: COLORREF = rgb(50, 52, 62);
const FG: COLORREF = rgb(236, 237, 242);
const DIM: COLORREF = rgb(140, 143, 158);
const SEL: COLORREF = rgb(56, 84, 140);
const HOVER: COLORREF = rgb(52, 54, 66);
const ACCENT: COLORREF = rgb(125, 180, 255);
const BORDER: COLORREF = rgb(80, 84, 100);

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Existing(String),
    /// 入力した名前で新しいタグを作る
    New(String),
    /// 今の値を外す（話者の名前を「話者N」に戻す）
    Clear,
}

/// 小窓の文言と、候補一覧の読み書き
pub struct Spec {
    pub window_title: &'static str,
    /// 見出し（入力欄の上）
    pub title: String,
    pub cue: &'static str,
    /// 「＋ {new_label}「…」を追加」
    pub new_label: &'static str,
    pub empty_hint: &'static str,
    pub hint: &'static str,
    pub names: Vec<String>,
    /// 決めた名前を候補に足す
    pub touch: fn(&str),
    /// 候補から消す（右クリック）
    pub remove: fn(&str),
    /// Some なら、入力が空のとき末尾に「外す」行を出す
    pub clear_label: Option<String>,
}

impl Spec {
    pub fn tag(current: &Option<String>) -> Spec {
        Spec {
            window_title: "タグを付ける",
            title: match current {
                Some(t) => format!("この記録のタグ（いま: {t}）"),
                None => "この記録は何？ タグを付けると「タグ 日付 時刻.md」で保存".to_string(),
            },
            cue: "タグを入力して絞り込み・新規作成",
            new_label: "新しいタグ",
            empty_hint: "タグはまだありません。名前を入力して Enter で追加",
            hint: "↑↓ 選択　Enter 決定　Esc あとで　右クリック 削除",
            names: config::load().tags,
            touch: config::touch_tag,
            remove: config::remove_tag,
            clear_label: None,
        }
    }

    /// speaker_label は「話者2」など。current は今付いている名前
    pub fn speaker(speaker_label: &str, current: &Option<String>) -> Spec {
        Spec {
            window_title: "話者に名前を付ける",
            title: match current {
                Some(n) => format!("{speaker_label} の名前（いま: {n}）"),
                None => format!("{speaker_label} は誰？ 名前はこれまでの発言にも付きます"),
            },
            cue: "名前を入力して絞り込み・新規作成",
            new_label: "新しい名前",
            empty_hint: "名前を入力して Enter で付ける",
            hint: "↑↓ 選択　Enter 決定　Esc 閉じる　右クリック 候補から削除",
            names: config::load().speaker_names,
            touch: config::touch_speaker_name,
            remove: config::remove_speaker_name,
            clear_label: current.as_ref().map(|_| format!("名前を外す（{speaker_label} に戻す）")),
        }
    }

    fn items(&self, query: &str) -> Vec<Item> {
        let mut items = build_items(&self.names, query);
        if self.clear_label.is_some() && query.trim().is_empty() {
            items.truncate(MAX_ROWS - 1);
            items.push(Item::Clear);
        }
        items
    }
}

/// 入力に合う候補を並べる。一致するものがあればそれが先、無ければ「新しいタグ」が先頭
pub fn build_items(tags: &[String], query: &str) -> Vec<Item> {
    let q = query.trim();
    let ql = q.to_lowercase();
    let mut matched: Vec<&String> = tags.iter().filter(|t| ql.is_empty() || t.to_lowercase().contains(&ql)).collect();
    // 名前順（大文字小文字を区別しない。同じなら元の表記で）
    matched.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
    let mut items: Vec<Item> = matched.into_iter().take(MAX_ROWS).map(|t| Item::Existing(t.clone())).collect();
    let exact = tags.iter().any(|t| t.to_lowercase() == ql);
    if !q.is_empty() && !exact {
        if items.is_empty() {
            items.insert(0, Item::New(q.to_string()));
        } else {
            items.truncate(MAX_ROWS - 1);
            items.push(Item::New(q.to_string()));
        }
    }
    items
}

struct Picker {
    hwnd: HWND,
    edit: HWND,
    spec: Spec,
    items: Vec<Item>,
    sel: usize,
    hover: Option<usize>,
    current: Option<String>,
    font: HFONT,
    small: HFONT,
    edit_brush: HBRUSH,
    in_menu: bool,
}

thread_local! {
    static PICKER: RefCell<Option<Picker>> = const { RefCell::new(None) };
    /// 決定したときに呼ぶ（Some(名前)、「外す」なら None）。閉じただけなら呼ばない
    static ON_PICK: RefCell<Option<Box<dyn Fn(Option<String>)>>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Picker) -> R) -> Option<R> {
    PICKER.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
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

pub fn is_open() -> bool {
    PICKER.with(|p| p.borrow().is_some())
}

pub fn close() {
    let h = with(|p| p.hwnd);
    if let Some(h) = h {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

// レイアウト（96dpi 換算）
const W: f32 = 340.0;
const PAD: f32 = 10.0;
const TITLE_H: f32 = 24.0;
const EDIT_H: f32 = 30.0;
const ROW_H: f32 = 30.0;
const HINT_H: f32 = 26.0;

fn list_top(k: f32) -> i32 {
    ((PAD + TITLE_H + EDIT_H + 8.0) * k) as i32
}

fn resize(hwnd: HWND, rows: usize) {
    let k = scale(hwnd);
    let rows = rows.max(1);
    let h = list_top(k) + (rows as f32 * ROW_H * k) as i32 + ((HINT_H + PAD / 2.0) * k) as i32;
    unsafe {
        let mut rc = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rc);
        let _ = SetWindowPos(hwnd, None, 0, 0, (W * k) as i32, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// 開く。anchor（字幕ウィンドウ）の上に、入りきらなければ下に出す
pub fn open(anchor: HWND, spec: Spec, current: Option<String>, on_pick: impl Fn(Option<String>) + 'static) {
    if is_open() {
        close();
    }
    ON_PICK.with(|c| *c.borrow_mut() = Some(Box::new(on_pick)));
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
        let items = spec.items("");
        let mut arc = RECT::default();
        let _ = GetWindowRect(anchor, &mut arc);
        let rows = items.len().max(1);
        let h = list_top(k) + px(rows as f32 * ROW_H) + px(HINT_H + PAD / 2.0);
        let x = arc.left + px(12.0);
        let mut y = arc.top - h - px(8.0);
        if y < 0 {
            y = arc.bottom + px(8.0);
        }
        let wtitle = wide(spec.window_title);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            PCWSTR(wtitle.as_ptr()),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            px(W),
            h,
            Some(anchor),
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

        let f = font(px(15.0), 400);
        let small = font(px(12.0), 400);
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            px(PAD + 8.0),
            px(PAD + TITLE_H + 6.0),
            px(W - PAD * 2.0 - 16.0),
            px(EDIT_H - 10.0),
            Some(hwnd),
            Some(HMENU(ID_EDIT as isize as *mut _)),
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
        let cue = wide(spec.cue);
        // EM_SETCUEBANNER（入力前の薄い案内文）
        SendMessageW(edit, 0x1501, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize)));
        let _ = SetWindowSubclass(edit, Some(edit_proc), 1, 0);

        PICKER.with(|p| {
            *p.borrow_mut() = Some(Picker {
                hwnd,
                edit,
                spec,
                items,
                sel: 0,
                hover: None,
                current,
                font: f,
                small,
                edit_brush: CreateSolidBrush(EDIT_BG),
                in_menu: false,
            })
        });
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
    }
}

fn refilter() {
    let hwnd = with(|p| {
        let q = unsafe {
            let n = GetWindowTextLengthW(p.edit);
            let mut buf = vec![0u16; n as usize + 1];
            let got = GetWindowTextW(p.edit, &mut buf);
            String::from_utf16_lossy(&buf[..got as usize])
        };
        p.items = p.spec.items(&q);
        p.sel = 0;
        p.hover = None;
        (p.hwnd, p.items.len())
    });
    if let Some((h, n)) = hwnd {
        resize(h, n);
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

fn choose(index: usize) {
    let picked = with(|p| p.items.get(index).cloned()).flatten();
    let Some(item) = picked else { return };
    let value = match item {
        Item::Existing(t) | Item::New(t) => Some(t),
        Item::Clear => None,
    };
    if let (Some(v), Some(touch)) = (&value, with(|p| p.spec.touch)) {
        touch(v);
    }
    // 閉じると WM_DESTROY でコールバックが消えるので、先に取り出しておく
    let cb = ON_PICK.with(|c| c.borrow_mut().take());
    close();
    if let Some(cb) = cb {
        cb(value);
    }
}

fn move_sel(d: i32) {
    let h = with(|p| {
        if !p.items.is_empty() {
            let n = p.items.len() as i32;
            p.sel = ((p.sel as i32 + d).rem_euclid(n)) as usize;
        }
        p.hwnd
    });
    if let Some(h) = h {
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
            VK_UP => {
                move_sel(-1);
                return LRESULT(0);
            }
            VK_DOWN | VK_TAB => {
                move_sel(1);
                return LRESULT(0);
            }
            VK_RETURN => {
                let sel = with(|p| p.sel).unwrap_or(0);
                choose(sel);
                return LRESULT(0);
            }
            VK_ESCAPE => {
                close();
                return LRESULT(0);
            }
            _ => {}
        },
        // Enter / Esc / Tab の WM_CHAR はビープ音になるので捨てる
        WM_CHAR if matches!(wp.0 as u32, 0x0D | 0x1B | 0x09) => return LRESULT(0),
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

fn row_at(hwnd: HWND, y: i32) -> Option<usize> {
    let k = scale(hwnd);
    let top = list_top(k);
    if y < top {
        return None;
    }
    let i = ((y - top) as f32 / (ROW_H * k)) as usize;
    with(|p| (i < p.items.len()).then_some(i)).flatten()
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
        let text = |x: i32, y: i32, s: &str, c: COLORREF| {
            let ws: Vec<u16> = s.encode_utf16().collect();
            SetTextColor(hdc, c);
            let _ = TextOutW(hdc, x, y, &ws);
        };
        fill(0, 0, w, h, BG);
        SetBkMode(hdc, TRANSPARENT);
        with(|p| {
            let pad = px(PAD);
            // 見出し
            SelectObject(hdc, p.small.into());
            text(pad + px(2.0), pad + px(3.0), &p.spec.title, DIM);
            // 入力欄の背景（EDIT の周りを角丸に）
            round(pad, pad + px(TITLE_H), w - pad, pad + px(TITLE_H + EDIT_H), px(10.0), EDIT_BG);
            // 候補
            SelectObject(hdc, p.font.into());
            let top = list_top(k);
            let rh = px(ROW_H);
            if p.items.is_empty() {
                text(pad + px(8.0), top + px(6.0), p.spec.empty_hint, DIM);
            }
            for (i, it) in p.items.iter().enumerate() {
                let y = top + rh * i as i32;
                if i == p.sel {
                    round(pad, y + px(2.0), w - pad, y + rh - px(2.0), px(8.0), SEL);
                } else if p.hover == Some(i) {
                    round(pad, y + px(2.0), w - pad, y + rh - px(2.0), px(8.0), HOVER);
                }
                let ty = y + px(6.0);
                match it {
                    Item::Existing(t) => {
                        let mark = if p.current.as_deref() == Some(t.as_str()) { "✓ " } else { "" };
                        text(pad + px(10.0), ty, &format!("{mark}{t}"), FG);
                    }
                    Item::New(t) => text(pad + px(10.0), ty, &format!("＋ {}「{t}」を追加", p.spec.new_label), ACCENT),
                    Item::Clear => text(pad + px(10.0), ty, p.spec.clear_label.as_deref().unwrap_or(""), DIM),
                }
            }
            // 操作のヒント
            SelectObject(hdc, p.small.into());
            text(pad + px(2.0), h - px(HINT_H) + px(3.0), p.spec.hint, DIM);
        });
        let _ = BitBlt(hdc_win, 0, 0, w, h, Some(hdc), 0, 0, SRCCOPY);
        SelectObject(hdc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(hdc);
    }
}

fn delete_menu(hwnd: HWND, index: usize) {
    let Some(Some(Item::Existing(tag))) = with(|p| p.items.get(index).cloned()) else { return };
    with(|p| p.in_menu = true);
    let cmd = unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        let t = wide(&format!("「{tag}」を一覧から削除"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_DELETE, PCWSTR(t.as_ptr()));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let r = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        r.0 as usize
    };
    with(|p| p.in_menu = false);
    if cmd == MENU_DELETE {
        if let Some(remove) = with(|p| p.spec.remove) {
            remove(&tag);
        }
        with(|p| p.spec.names.retain(|t| *t != tag));
        refilter();
    }
    unsafe {
        if let Some(e) = with(|p| p.edit) {
            let _ = SetFocus(Some(e));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            // EN_CHANGE
            if (wp.0 & 0xFFFF) as i32 == ID_EDIT && ((wp.0 >> 16) & 0xFFFF) as u32 == 0x0300 {
                refilter();
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wp.0 as *mut _);
            SetTextColor(hdc, FG);
            SetBkColor(hdc, EDIT_BG);
            LRESULT(with(|p| p.edit_brush.0 as isize).unwrap_or(0))
        }
        WM_MOUSEMOVE => {
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let row = row_at(hwnd, y);
            let changed = with(|p| {
                let c = p.hover != row;
                p.hover = row;
                c
            })
            .unwrap_or(false);
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(i) = row_at(hwnd, y) {
                choose(i);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(i) = row_at(hwnd, y) {
                delete_menu(hwnd, i);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // ほかをクリックしたら閉じる（右クリックメニュー中は除く）
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE && !with(|p| p.in_menu).unwrap_or(true) {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            } else if (wp.0 & 0xFFFF) as u32 != WA_INACTIVE {
                if let Some(e) = with(|p| p.edit) {
                    let _ = SetFocus(Some(e));
                }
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
            let old = PICKER.with(|p| p.borrow_mut().take());
            if let Some(p) = old {
                let _ = DeleteObject(p.font.into());
                let _ = DeleteObject(p.small.into());
                let _ = DeleteObject(p.edit_brush.into());
            }
            ON_PICK.with(|c| *c.borrow_mut() = None);
            crate::ui::refresh();
            crate::ui::tag_picker_closed();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags() -> Vec<String> {
        ["サンプル商事MTG", "projAハドル", "projA MTG", "projB定例"].iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn empty_query_lists_all_by_name() {
        let items = build_items(&tags(), "");
        let names: Vec<_> = items.iter().map(|i| match i { Item::Existing(t) | Item::New(t) => t.as_str(), Item::Clear => "" }).collect();
        assert_eq!(names, vec!["projA MTG", "projAハドル", "projB定例", "サンプル商事MTG"]);
    }

    #[test]
    fn filters_case_insensitively_and_offers_new_last() {
        let items = build_items(&tags(), "PROJA");
        assert_eq!(items, vec![Item::Existing("projA MTG".into()), Item::Existing("projAハドル".into()), Item::New("PROJA".into())]);
    }

    #[test]
    fn no_match_puts_new_first() {
        let items = build_items(&tags(), " projC定例 ");
        assert_eq!(items, vec![Item::New("projC定例".into())]);
    }

    #[test]
    fn exact_match_does_not_offer_new() {
        let items = build_items(&tags(), "projB定例");
        assert_eq!(items, vec![Item::Existing("projB定例".into())]);
    }
}
