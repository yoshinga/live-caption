//! 議事録のプロンプトを編集する簡易エディタ。設定画面の「議事録」→「編集…」から開く。
//! 同じ画面で、消す相槌の一覧（1 行に 1 つ。settings.json の fillers）も編集する（Kind）。
//!
//! 複数行の標準 EDIT と「保存」「既定に戻す」「閉じる」ボタンだけの小さなウィンドウ。
//! Ctrl+S で保存、Esc で閉じる（未保存なら保存するか聞く）。
//! 開くファイルは呼び出し側が決める（既定の設定なら minutes::prompt_path()、タグ別ならそのタグのプロンプト）。
//! ファイルがまだ無ければ既定のプロンプトを表示し、保存したときに作る。

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::minutes;
use crate::util::wide;

/// 何を編集しているか
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// 議事録のプロンプト（path のファイル）
    Minutes,
    /// 消す相槌の一覧（settings.json。path は使わない）
    Fillers,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::Minutes => "議事録のプロンプト",
            Kind::Fillers => "消す相槌",
        }
    }

    fn default_text(self) -> String {
        match self {
            Kind::Minutes => minutes::DEFAULT_PROMPT.to_string(),
            Kind::Fillers => crate::config::DEFAULT_FILLERS.join("\n"),
        }
    }

    fn load(self, path: &std::path::Path) -> String {
        match self {
            Kind::Minutes => minutes::load_prompt_at(path),
            Kind::Fillers => crate::config::load().fillers.join("\n"),
        }
    }

    fn save(self, path: &std::path::Path, text: &str) -> Result<(), String> {
        let text = text.replace("\r\n", "\n");
        match self {
            Kind::Minutes => minutes::save_prompt_at(path, &text),
            Kind::Fillers => {
                let mut v: Vec<String> = Vec::new();
                for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    if !v.iter().any(|x| x == l) {
                        v.push(l.to_string());
                    }
                }
                let mut s = crate::config::load();
                s.fillers = v;
                crate::config::save(&s);
                crate::ui::settings_saved();
                Ok(())
            }
        }
    }

    fn reset_question(self) -> &'static str {
        match self {
            Kind::Minutes => "既定のプロンプトを読み込みますか？\n（「保存」を押すまでファイルは変わりません）",
            Kind::Fillers => "既定の相槌の一覧を読み込みますか？\n（「保存」を押すまで設定は変わりません）",
        }
    }
}

const CLASS: PCWSTR = w!("LiveCaptionPromptEditor");
const ID_EDIT: i32 = 100;
const ID_SAVE: i32 = 101;
const ID_RESET: i32 = 102;
const ID_CLOSE: i32 = 103;
const WM_APP_SAVE: u32 = WM_APP + 1;
const WM_APP_ESC: u32 = WM_APP + 2;
const EM_SETMODIFY_: u32 = 0x00B9;
const EM_GETMODIFY_: u32 = 0x00B8;
const EM_SETLIMITTEXT_: u32 = 0x00C5;
const EM_SETSEL_: u32 = 0x00B1;

static HWND_EDITOR: AtomicIsize = AtomicIsize::new(0);

struct St {
    edit: HWND,
    help: HWND,
    buttons: [HWND; 3],
    font: HFONT,
    font_mono: HFONT,
    k: f32,
    kind: Kind,
    /// 編集しているファイルと、タイトルに出す名前（「既定」「タグ: 定例MTG」など）
    path: PathBuf,
    label: String,
    /// 保存したときに呼ぶ（設定画面の表示を更新する）
    on_saved: fn(),
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn with_st<T>(f: impl FnOnce(&mut St) -> T) -> Option<T> {
    ST.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

unsafe fn make_font(px: i32, face: PCWSTR) -> HFONT {
    CreateFontW(-px, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32, face)
}

/// EDIT は改行に CRLF を使う
fn to_crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

unsafe fn set_text(h: HWND, s: &str) {
    let t = wide(&to_crlf(s));
    let _ = SetWindowTextW(h, PCWSTR(t.as_ptr()));
    SendMessageW(h, EM_SETMODIFY_, Some(WPARAM(0)), Some(LPARAM(0)));
}

unsafe fn get_text(h: HWND) -> String {
    let n = GetWindowTextLengthW(h);
    let mut buf = vec![0u16; n as usize + 1];
    let got = GetWindowTextW(h, &mut buf);
    String::from_utf16_lossy(&buf[..got as usize]).replace("\r\n", "\n")
}

fn help_text(kind: Kind) -> String {
    match kind {
        Kind::Minutes => {
            let items: Vec<&str> = minutes::PLACEHOLDERS.iter().map(|(k, _)| *k).collect();
            format!(
                "差し込み項目: {}\r\n{{{{文字起こし}}}} を書かなければ、本文は末尾に付け足します。Ctrl+S で保存、Esc で閉じます。",
                items.join("  ")
            )
        }
        Kind::Fillers => "1 行に 1 つ。発言を句読点で区切った全部がこの一覧のどれかと完全に一致したら、相槌だけの発言として字幕と書き出しから消します\r\n\
（例:「はい。」「ええ、ええ。」は消え、「はい。承知しました。」は残ります）。Ctrl+S で保存、Esc で閉じます。"
            .into(),
    }
}

/// path のプロンプトを編集するエディタを開く。同じファイルを開いていれば前に出す。
/// 別のファイルを開いていれば、そちらを閉じて（未保存なら保存するか聞いて）から開く
pub fn open(owner: HWND, kind: Kind, path: PathBuf, label: &str, on_saved: fn()) {
    unsafe {
        let existing = HWND_EDITOR.load(Ordering::Relaxed);
        if existing != 0 {
            let h = HWND(existing as *mut _);
            if with_st(|st| st.path == path && st.kind == kind).unwrap_or(false) {
                let _ = ShowWindow(h, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(h);
                return;
            }
            if !confirm_close(h) {
                return;
            }
            let _ = DestroyWindow(h);
        }
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let k = GetDpiForWindow(owner).max(96) as f32 / 96.0;
        let (w, h) = ((820.0 * k) as i32, (680.0 * k) as i32);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST), &mut mi);
        let wa = mi.rcWork;
        let x = wa.left + ((wa.right - wa.left) - w).max(0) / 2;
        let y = wa.top + ((wa.bottom - wa.top) - h).max(0) / 2;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST,
            CLASS,
            w!("議事録のプロンプト"),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            w,
            h,
            Some(owner),
            None,
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        if hwnd.0.is_null() {
            return;
        }
        crate::ui::apply_capture_affinity(hwnd);
        let k = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        let font = make_font((14.0 * k) as i32, w!("Yu Gothic UI"));
        let font_mono = make_font((15.0 * k) as i32, w!("BIZ UDGothic"));

        let child = |class: PCWSTR, text: &str, style: WINDOW_STYLE, id: i32| -> HWND {
            let t = wide(text);
            let c = CreateWindowExW(WINDOW_EX_STYLE(0), class, PCWSTR(t.as_ptr()), WS_CHILD | WS_VISIBLE | style, 0, 0, 10, 10, Some(hwnd), Some(HMENU(id as isize as *mut _)), Some(hinst), None)
                .unwrap_or_default();
            SendMessageW(c, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            c
        };
        // ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN | ES_NOHIDESEL
        let edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP | WINDOW_STYLE(0x0004 | 0x0040 | 0x1000 | 0x0100),
            0,
            0,
            10,
            10,
            Some(hwnd),
            Some(HMENU(ID_EDIT as isize as *mut _)),
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font_mono.0 as usize)), Some(LPARAM(1)));
        SendMessageW(edit, EM_SETLIMITTEXT_, Some(WPARAM(1 << 20)), Some(LPARAM(0)));
        let m = (6.0 * k) as usize;
        SendMessageW(edit, 0x00D3 /* EM_SETMARGINS */, Some(WPARAM(3)), Some(LPARAM((m | (m << 16)) as isize)));
        let _ = SetWindowSubclass(edit, Some(edit_proc), 1, 0);
        set_text(edit, &kind.load(&path));

        let help = child(w!("STATIC"), &help_text(kind), WINDOW_STYLE(0), 0);
        let bs = WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP;
        let buttons = [
            child(w!("BUTTON"), "保存", bs, ID_SAVE),
            child(w!("BUTTON"), "既定に戻す", bs, ID_RESET),
            child(w!("BUTTON"), "閉じる", bs, ID_CLOSE),
        ];

        ST.with(|c| *c.borrow_mut() = Some(St { edit, help, buttons, font, font_mono, k, kind, path, label: label.to_string(), on_saved }));
        HWND_EDITOR.store(hwnd.0 as isize, Ordering::Relaxed);
        layout(hwnd);
        update_title(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
        SendMessageW(edit, EM_SETSEL_, Some(WPARAM(0)), Some(LPARAM(0)));
    }
}

unsafe fn layout(hwnd: HWND) {
    let Some((edit, help, buttons, k)) = with_st(|st| (st.edit, st.help, st.buttons, st.k)) else { return };
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let px = |v: f32| (v * k) as i32;
    let pad = px(10.0);
    let btn_h = px(30.0);
    let help_h = px(44.0);
    let bottom = rc.bottom - pad - btn_h;
    let _ = MoveWindow(help, pad, pad, rc.right - pad * 2, help_h, true);
    let top = pad + help_h + px(6.0);
    let _ = MoveWindow(edit, pad, top, rc.right - pad * 2, bottom - px(10.0) - top, true);
    // 左に「既定に戻す」、右に「保存」「閉じる」
    let bw = px(110.0);
    let _ = MoveWindow(buttons[1], pad, bottom, bw, btn_h, true);
    let _ = MoveWindow(buttons[2], rc.right - pad - bw, bottom, bw, btn_h, true);
    let _ = MoveWindow(buttons[0], rc.right - pad - bw * 2 - px(8.0), bottom, bw, btn_h, true);
}

fn modified() -> bool {
    with_st(|st| unsafe { SendMessageW(st.edit, EM_GETMODIFY_, None, None).0 != 0 }).unwrap_or(false)
}

unsafe fn update_title(hwnd: HWND) {
    let Some((label, path, kind)) = with_st(|st| (st.label.clone(), st.path.clone(), st.kind)) else { return };
    let mark = if modified() { "● " } else { "" };
    let t = match kind {
        Kind::Fillers => wide(&format!("{mark}{}", kind.title())),
        _ => wide(&format!("{mark}{}（{label}） — {}", kind.title(), path.display())),
    };
    let _ = SetWindowTextW(hwnd, PCWSTR(t.as_ptr()));
}

unsafe fn save(hwnd: HWND) -> bool {
    let Some((edit, on_saved, path, kind)) = with_st(|st| (st.edit, st.on_saved, st.path.clone(), st.kind)) else { return false };
    match kind.save(&path, &get_text(edit)) {
        Ok(()) => {
            SendMessageW(edit, EM_SETMODIFY_, Some(WPARAM(0)), Some(LPARAM(0)));
            update_title(hwnd);
            on_saved();
            true
        }
        Err(e) => {
            let t = wide(&e);
            let c = wide(kind.title());
            MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), MB_OK | MB_ICONWARNING);
            false
        }
    }
}

unsafe fn reset(hwnd: HWND) {
    let Some(kind) = with_st(|st| st.kind) else { return };
    let q = wide(kind.reset_question());
    let c = wide(kind.title());
    let r = MessageBoxW(Some(hwnd), PCWSTR(q.as_ptr()), PCWSTR(c.as_ptr()), MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2);
    if r != IDOK {
        return;
    }
    if let Some(edit) = with_st(|st| st.edit) {
        set_text(edit, &kind.default_text());
        // 保存するまでは未保存の扱い
        SendMessageW(edit, EM_SETMODIFY_, Some(WPARAM(1)), Some(LPARAM(0)));
    }
    update_title(hwnd);
}

/// 閉じてよいか（未保存なら保存するか聞く）
unsafe fn confirm_close(hwnd: HWND) -> bool {
    if !modified() {
        return true;
    }
    let c = wide(with_st(|st| st.kind).unwrap_or(Kind::Minutes).title());
    let r = MessageBoxW(Some(hwnd), w!("変更を保存しますか？"), PCWSTR(c.as_ptr()), MB_YESNOCANCEL | MB_ICONQUESTION);
    match r {
        IDYES => save(hwnd),
        IDNO => true,
        _ => false,
    }
}

/// Ctrl+S / Ctrl+A / Esc を扱う
unsafe extern "system" fn edit_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    if msg == WM_KEYDOWN {
        let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
        let key = wp.0 as u16;
        if ctrl && key == b'S' as u16 {
            if let Ok(p) = GetParent(h) {
                let _ = PostMessageW(Some(p), WM_APP_SAVE, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }
        if ctrl && key == b'A' as u16 {
            SendMessageW(h, EM_SETSEL_, Some(WPARAM(0)), Some(LPARAM(-1)));
            return LRESULT(0);
        }
        if key == VK_ESCAPE.0 {
            if let Ok(p) = GetParent(h) {
                let _ = PostMessageW(Some(p), WM_APP_ESC, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }
    }
    // Ctrl+S / Ctrl+A の WM_CHAR（制御文字）を入れない
    if msg == WM_CHAR && (wp.0 == 0x13 || wp.0 == 0x01) {
        return LRESULT(0);
    }
    DefSubclassProc(h, msg, wp, lp)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE => {
            layout(hwnd);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let k = with_st(|st| st.k).unwrap_or(1.0);
            let mmi = &mut *(lp.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize = POINT { x: (520.0 * k) as i32, y: (360.0 * k) as i32 };
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as i32;
            let code = ((wp.0 >> 16) & 0xFFFF) as u32;
            match id {
                ID_SAVE => {
                    save(hwnd);
                }
                ID_RESET => reset(hwnd),
                ID_CLOSE => {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                // EN_CHANGE: 未保存の印を付ける
                ID_EDIT if code == 0x0300 => update_title(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_SAVE => {
            save(hwnd);
            LRESULT(0)
        }
        WM_APP_ESC => {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        WM_CLOSE => {
            if confirm_close(hwnd) {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            HWND_EDITOR.store(0, Ordering::Relaxed);
            if let Some(st) = ST.with(|c| c.borrow_mut().take()) {
                let _ = DeleteObject(st.font.into());
                let _ = DeleteObject(st.font_mono.into());
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
