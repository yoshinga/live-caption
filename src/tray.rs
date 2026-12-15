//! タスクトレイアイコン。画像リソースは持たず、丸の上に字幕の 2 行を描いたアイコンを実行時に生成する。
//! 同じ絵を .ico ファイルにも書き出せる（デスクトップのショートカット用）。

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::wide;

pub const ICON_ID: u32 = 1;
pub const WM_APP_TRAY: u32 = WM_APP + 3;

pub const COLOR_IDLE: (u8, u8, u8) = (0x4A, 0x5A, 0x78);
pub const COLOR_REC: (u8, u8, u8) = (0xE5, 0x48, 0x4D);

pub struct Icons {
    pub idle: HICON,
    pub recording: HICON,
}

impl Icons {
    pub fn new() -> Icons {
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as usize;
        Icons { idle: make_icon(size, COLOR_IDLE), recording: make_icon(size, COLOR_REC) }
    }
}

fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (vx, vy) = (bx - ax, by - ay);
    let t = (((px - ax) * vx + (py - ay) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
    let (dx, dy) = (px - ax - vx * t, py - ay - vy * t);
    (dx * dx + dy * dy).sqrt()
}

/// 字幕の 2 行（長い行と短い行）までの符号付き距離（負=内側）
fn caption_sdf(x: f32, y: f32) -> f32 {
    let l1 = seg_dist(x, y, 0.27, 0.42, 0.73, 0.42) - 0.065;
    let l2 = seg_dist(x, y, 0.27, 0.62, 0.58, 0.62) - 0.065;
    l1.min(l2)
}

/// size×size の BGRA（ストレートアルファ、上から下）
pub fn render(size: usize, bg: (u8, u8, u8)) -> Vec<u32> {
    let mut px = vec![0u32; size * size];
    let s = size as f32;
    for yy in 0..size {
        for xx in 0..size {
            let (x, y) = ((xx as f32 + 0.5) / s, (yy as f32 + 0.5) / s);
            let d_circle = ((x - 0.5).powi(2) + (y - 0.5).powi(2)).sqrt() - 0.48;
            let a_bg = (0.5 - d_circle * s).clamp(0.0, 1.0);
            let a_fg = (0.5 - caption_sdf(x, y) * s).clamp(0.0, 1.0) * a_bg;
            let mix = |c: u8| (c as f32 * (1.0 - a_fg) + 255.0 * a_fg) as u32;
            let a = (a_bg * 255.0) as u32;
            px[yy * size + xx] = (a << 24) | (mix(bg.0) << 16) | (mix(bg.1) << 8) | mix(bg.2);
        }
    }
    px
}

pub fn make_icon(size: usize, bg: (u8, u8, u8)) -> HICON {
    let px = render(size, bg);
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
        }
        // モノクロビットマップの各行は 2 バイト境界
        let mask_bits = vec![0u8; (size + 15) / 16 * 2 * size];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, Some(mask_bits.as_ptr() as *const _));
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

/// 16/24/32/48/256 px を含む .ico を書き出す（32bpp BMP 形式）
pub fn write_ico(path: &std::path::Path) -> std::io::Result<()> {
    let sizes = [16usize, 24, 32, 48, 256];
    let mut images: Vec<Vec<u8>> = Vec::new();
    for &s in &sizes {
        let px = render(s, COLOR_IDLE);
        let mut b = Vec::new();
        // BITMAPINFOHEADER（高さは XOR+AND の 2 倍）
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&(s as i32).to_le_bytes());
        b.extend_from_slice(&((s * 2) as i32).to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(&[0u8; 24]);
        // 色（下から上）
        for row in (0..s).rev() {
            for col in 0..s {
                b.extend_from_slice(&px[row * s + col].to_le_bytes());
            }
        }
        // AND マスク（全部 0。各行 4 バイト境界）
        let stride = (s + 31) / 32 * 4;
        b.extend(std::iter::repeat(0u8).take(stride * s));
        images.push(b);
    }
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len();
    for (i, &s) in sizes.iter().enumerate() {
        let dim = if s >= 256 { 0u8 } else { s as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(images[i].len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += images[i].len();
    }
    for img in &images {
        out.extend_from_slice(img);
    }
    std::fs::write(path, out)
}

fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn copy_into(dst: &mut [u16], s: &str) {
    let w = wide(s);
    let n = w.len().min(dst.len());
    dst[..n].copy_from_slice(&w[..n]);
    dst[dst.len() - 1] = 0;
}

pub fn add(hwnd: HWND, icon: HICON, tip: &str) {
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_APP_TRAY;
    nid.hIcon = icon;
    copy_into(&mut nid.szTip, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
}

pub fn set(hwnd: HWND, icon: HICON, tip: &str) {
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_ICON | NIF_TIP;
    nid.hIcon = icon;
    copy_into(&mut nid.szTip, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn remove(hwnd: HWND) {
    let nid = base_nid(hwnd);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// トレイからの通知（バルーン / トースト）
pub fn balloon(hwnd: HWND, title: &str, text: &str) {
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_INFO;
    copy_into(&mut nid.szInfoTitle, title);
    copy_into(&mut nid.szInfo, text);
    nid.dwInfoFlags = NIIF_INFO;
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}
