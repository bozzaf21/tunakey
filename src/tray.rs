use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    SetForegroundWindow, TrackPopupMenu, HICON, ICONINFO, MF_SEPARATOR, MF_STRING, SW_SHOWNORMAL,
    TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN, WM_APP,
};

pub const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
pub const WM_APP_UPDATE_STATUS: u32 = WM_APP + 2;

pub const CMD_TOGGLE_PAUSE: u32 = 1001;
pub const CMD_OPEN_CONFIG: u32 = 1002;
pub const CMD_RELOAD_CONFIG: u32 = 1003;
pub const CMD_QUIT: u32 = 1004;
pub const CMD_TOGGLE_IME: u32 = 1005;

const TRAY_ICON_ID: u32 = 1;
const ICON_SIZE: i32 = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayStatus {
    Active,
    ActiveEnglish,
    Paused,
    Translating,
    Error(String),
}

impl TrayStatus {
    pub fn tooltip(&self) -> String {
        match self {
            Self::Active => "TunaKey [V] — Gõ Telex (Alt+Z: Anh/Việt | Space×3: Dịch)".to_string(),
            Self::ActiveEnglish => {
                "TunaKey [E] — Gõ tiếng Anh (Alt+Z: bật Telex | Space×3: Dịch)".to_string()
            }
            Self::Paused => "TunaKey — Tạm dừng".to_string(),
            Self::Translating => "TunaKey — Đang dịch...".to_string(),
            Self::Error(msg) => {
                let single_line = msg.replace(['\r', '\n'], " ");
                format!("TunaKey — Lỗi: {single_line}")
            }
        }
    }
}

pub fn encode_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn write_tooltip_utf16(buf: &mut [u16; 128], text: &str) {
    buf.fill(0);
    for (dst, unit) in buf.iter_mut().take(127).zip(text.encode_utf16()) {
        *dst = unit;
    }
}

#[derive(Clone, Copy)]
enum IconKind {
    Active,
    ActiveEnglish,
    Paused,
    Translating,
    Error,
}

fn create_status_icon(kind: IconKind) -> HICON {
    struct IconPalette {
        bg: (u8, u8, u8),
        glyph_bang: bool,
        badge_dot: Option<(u8, u8, u8)>,
    }

    let palette = match kind {
        IconKind::Active => IconPalette {
            bg: (14, 165, 164),
            glyph_bang: false,
            badge_dot: None,
        },
        IconKind::ActiveEnglish => IconPalette {
            bg: (79, 70, 229),
            glyph_bang: false,
            badge_dot: Some((245, 158, 11)),
        },
        IconKind::Paused => IconPalette {
            bg: (100, 116, 139),
            glyph_bang: false,
            badge_dot: Some((245, 158, 11)),
        },
        IconKind::Translating => IconPalette {
            bg: (37, 99, 235),
            glyph_bang: false,
            badge_dot: Some((56, 189, 248)),
        },
        IconKind::Error => IconPalette {
            bg: (220, 38, 38),
            glyph_bang: true,
            badge_dot: None,
        },
    };
    let (bg_r, bg_g, bg_b) = palette.bg;
    let glyph_bang = palette.glyph_bang;
    let badge_dot = palette.badge_dot;

    let mut pixels = [0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];
    let size_f = ICON_SIZE as f32;
    let center = (size_f - 1.0) * 0.5;

    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let fx = x as f32 - center;
            let fy = y as f32 - center;

            // Signed distance for rounded square: half-extent 13.5, corner radius 6.0.
            let qx = fx.abs() - 7.5;
            let qy = fy.abs() - 7.5;
            let out_dist = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt()
                + qx.max(qy).min(0.0)
                - 6.0;

            let coverage = (0.5 - out_dist).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }

            let mut r = bg_r as f32;
            let mut g = bg_g as f32;
            let mut b = bg_b as f32;

            // Subtle top-to-bottom shading for depth.
            let shade = 1.06 - (y as f32 / size_f) * 0.14;
            r = (r * shade).min(255.0);
            g = (g * shade).min(255.0);
            b = (b * shade).min(255.0);

            // Crisp border highlight.
            if out_dist > -1.3 {
                r = (r + 18.0).min(255.0);
                g = (g + 18.0).min(255.0);
                b = (b + 18.0).min(255.0);
            }

            let in_glyph = if glyph_bang {
                // Exclamation mark "!"
                let bar = (14..=17).contains(&x) && (7..=19).contains(&y);
                let dot = (14..=17).contains(&x) && (22..=25).contains(&y);
                bar || dot
            } else {
                // Bold geometric "T"
                let top_bar = (8..=23).contains(&x) && (8..=11).contains(&y);
                let stem = (14..=17).contains(&x) && (12..=24).contains(&y);
                top_bar || stem
            };

            if in_glyph {
                r = 255.0;
                g = 255.0;
                b = 255.0;
            }

            if let Some((dr, dg, db)) = badge_dot {
                let dx = x as f32 - 24.5;
                let dy = y as f32 - 24.5;
                let d2 = dx * dx + dy * dy;
                if d2 <= 22.0 {
                    // White ring around indicator dot.
                    r = 255.0;
                    g = 255.0;
                    b = 255.0;
                }
                if d2 <= 12.25 {
                    r = dr as f32;
                    g = dg as f32;
                    b = db as f32;
                }
            }

            let a = (coverage * 255.0).round() as u8;
            // Premultiply RGB for 32bpp ARGB icon rendering.
            let alpha_f = a as f32 / 255.0;
            let idx = ((y * ICON_SIZE + x) * 4) as usize;
            pixels[idx] = (b * alpha_f).round() as u8;
            pixels[idx + 1] = (g * alpha_f).round() as u8;
            pixels[idx + 2] = (r * alpha_f).round() as u8;
            pixels[idx + 3] = a;
        }
    }

    unsafe {
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: ICON_SIZE,
            biHeight: -ICON_SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        let hdc = GetDC(null_mut());
        let mut bits: *mut core::ffi::c_void = null_mut();
        let hbm_color: HBITMAP =
            CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        ReleaseDC(null_mut(), hdc);

        if hbm_color.is_null() || bits.is_null() {
            if !hbm_color.is_null() {
                DeleteObject(hbm_color);
            }
            return null_mut();
        }

        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());

        let mask_bytes = [0u8; ((ICON_SIZE * ICON_SIZE) / 8) as usize];
        let hbm_mask: HBITMAP = CreateBitmap(ICON_SIZE, ICON_SIZE, 1, 1, mask_bytes.as_ptr() as _);

        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let hicon = CreateIconIndirect(&info);

        DeleteObject(hbm_color);
        if !hbm_mask.is_null() {
            DeleteObject(hbm_mask);
        }
        hicon
    }
}

pub struct TrayManager {
    hwnd: HWND,
    icon_active: HICON,
    icon_english: HICON,
    icon_paused: HICON,
    icon_translating: HICON,
    icon_error: HICON,
    current_status: TrayStatus,
}

impl TrayManager {
    pub fn new(hwnd: HWND, initial_status: TrayStatus) -> Self {
        let manager = Self {
            hwnd,
            icon_active: create_status_icon(IconKind::Active),
            icon_english: create_status_icon(IconKind::ActiveEnglish),
            icon_paused: create_status_icon(IconKind::Paused),
            icon_translating: create_status_icon(IconKind::Translating),
            icon_error: create_status_icon(IconKind::Error),
            current_status: initial_status,
        };
        manager.add_icon();
        manager
    }

    fn icon_for(&self, status: &TrayStatus) -> HICON {
        match status {
            TrayStatus::Active => self.icon_active,
            TrayStatus::ActiveEnglish => self.icon_english,
            TrayStatus::Paused => self.icon_paused,
            TrayStatus::Translating => self.icon_translating,
            TrayStatus::Error(_) => self.icon_error,
        }
    }

    fn build_nid(&self, status: &TrayStatus) -> NOTIFYICONDATAW {
        let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = self.icon_for(status);
        write_tooltip_utf16(&mut nid.szTip, &status.tooltip());
        nid
    }

    pub fn add_icon(&self) {
        let nid = self.build_nid(&self.current_status);
        unsafe {
            Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    pub fn set_status(&mut self, status: TrayStatus) {
        self.current_status = status;
        let nid = self.build_nid(&self.current_status);
        unsafe {
            if Shell_NotifyIconW(NIM_MODIFY, &nid) == 0 {
                Shell_NotifyIconW(NIM_ADD, &nid);
            }
        }
    }

    pub fn show_context_menu(&self, is_enabled: bool, is_ime_enabled: bool) -> Option<u32> {
        unsafe {
            let hmenu = CreatePopupMenu();
            if hmenu.is_null() {
                return None;
            }

            let ime_label = if is_ime_enabled {
                encode_wide_null("Gõ tiếng Việt: Bật [V] (Alt+Z)")
            } else {
                encode_wide_null("Gõ tiếng Việt: Tắt [E] (Alt+Z)")
            };
            let toggle_label = if is_enabled {
                encode_wide_null("Tạm dừng")
            } else {
                encode_wide_null("Bật")
            };
            let open_cfg_label = encode_wide_null("Mở cấu hình");
            let reload_cfg_label = encode_wide_null("Tải lại cấu hình");
            let quit_label = encode_wide_null("Thoát");

            AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_IME as usize, ime_label.as_ptr());
            AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_PAUSE as usize, toggle_label.as_ptr());
            AppendMenuW(hmenu, MF_STRING, CMD_OPEN_CONFIG as usize, open_cfg_label.as_ptr());
            AppendMenuW(hmenu, MF_STRING, CMD_RELOAD_CONFIG as usize, reload_cfg_label.as_ptr());
            AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
            AppendMenuW(hmenu, MF_STRING, CMD_QUIT as usize, quit_label.as_ptr());

            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            SetForegroundWindow(self.hwnd);

            let cmd = TrackPopupMenu(
                hmenu,
                TPM_RIGHTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                null(),
            );
            DestroyMenu(hmenu);

            if cmd > 0 {
                Some(cmd as u32)
            } else {
                None
            }
        }
    }
}

impl Drop for TrayManager {
    fn drop(&mut self) {
        unsafe {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = TRAY_ICON_ID;
            Shell_NotifyIconW(NIM_DELETE, &nid);

            for icon in [
                self.icon_active,
                self.icon_english,
                self.icon_paused,
                self.icon_translating,
                self.icon_error,
            ] {
                if !icon.is_null() {
                    DestroyIcon(icon);
                }
            }
        }
    }
}

pub fn open_file_in_shell(path: &std::path::Path) {
    let verb = encode_wide_null("open");
    let target = encode_wide_null(&path.to_string_lossy());
    unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_truncation_fits_within_128_u16_with_nul() {
        let mut buf = [0u16; 128];
        let long = "a".repeat(250);
        write_tooltip_utf16(&mut buf, &long);
        assert_eq!(buf[127], 0);
        assert_eq!(buf[126], b'a' as u16);
    }

    #[test]
    fn tray_status_tooltips_are_clean_single_line() {
        let err = TrayStatus::Error("line1\r\nline2".to_string());
        assert_eq!(err.tooltip(), "TunaKey — Lỗi: line1  line2");
        assert!(!TrayStatus::Active.tooltip().is_empty());
        assert!(!TrayStatus::Paused.tooltip().is_empty());
        assert!(!TrayStatus::Translating.tooltip().is_empty());
    }
}
