#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clipboard;
mod config;
mod input;
mod json;
mod state_machine;
mod telex;
mod text;
mod translator;
mod tray;

use crate::config::{config_path_next_to_exe, load_or_create_config, Config};
use crate::state_machine::{HookDecision, KeyEvent, TripleSpaceStateMachine, TUNAKEY_EXTRA_INFO};
use crate::telex::TelexEngine;
use crate::tray::{
    encode_wide_null, open_file_in_shell, TrayManager, TrayStatus, CMD_OPEN_CONFIG, CMD_QUIT,
    CMD_RELOAD_CONFIG, CMD_TOGGLE_IME, CMD_TOGGLE_PAUSE, WM_APP_UPDATE_STATUS, WM_TRAY_CALLBACK,
};
use std::cell::RefCell;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
    WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CAPITAL, VK_LSHIFT, VK_RSHIFT, VK_SHIFT, VK_Z,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, GetMessageW, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK,
    KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_CONTEXTMENU, WM_CREATE,
    WM_DESTROY, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

const WORKER_STACK_BYTES: usize = 192 * 1024;

struct MutexGuardHandle(HANDLE);

impl Drop for MutexGuardHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct HookGuard(HHOOK);

impl Drop for HookGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                UnhookWindowsHookEx(self.0);
            }
        }
    }
}

struct TranslatingGuard<'a>(&'a AtomicBool);

impl Drop for TranslatingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct TrimWorkingSetOnDrop;

impl Drop for TrimWorkingSetOnDrop {
    fn drop(&mut self) {
        trim_working_set();
    }
}

fn trim_working_set() {
    unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

struct SharedState {
    config_path: Option<PathBuf>,
    config: RwLock<Config>,
    enabled: AtomicBool,
    ime_enabled: AtomicBool,
    is_translating: AtomicBool,
    hwnd_raw: AtomicIsize,
}

impl SharedState {
    fn hwnd(&self) -> HWND {
        self.hwnd_raw.load(Ordering::Acquire) as HWND
    }

    fn idle_status(&self) -> TrayStatus {
        if !self.enabled.load(Ordering::Acquire) {
            TrayStatus::Paused
        } else if self.ime_enabled.load(Ordering::Acquire) {
            TrayStatus::Active
        } else {
            TrayStatus::ActiveEnglish
        }
    }

    fn post_status(&self, status: TrayStatus) {
        let hwnd = self.hwnd();
        if hwnd.is_null() {
            return;
        }
        let boxed = Box::new(status);
        let ptr = Box::into_raw(boxed) as LPARAM;
        let ok = unsafe { PostMessageW(hwnd, WM_APP_UPDATE_STATUS, 0, ptr) };
        if ok == 0 {
            // Reclaim allocation if window is already gone.
            unsafe {
                drop(Box::from_raw(ptr as *mut TrayStatus));
            }
        }
    }
}

struct HookContext {
    state_machine: TripleSpaceStateMachine,
    telex: TelexEngine,
    swallow_key_up: [bool; 256],
    last_hwnd: isize,
    trigger_tx: SyncSender<()>,
    shared: Arc<SharedState>,
}

thread_local! {
    static HOOK_CTX: RefCell<Option<HookContext>> = const { RefCell::new(None) };
}

unsafe extern "system" fn low_level_mouse_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code >= 0
        && matches!(
            w_param as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
        )
    {
        HOOK_CTX.with(|cell| {
            if let Some(ctx) = cell.borrow_mut().as_mut() {
                ctx.telex.clear();
                ctx.state_machine.reset_sequence();
            }
        });
    }
    CallNextHookEx(null_mut(), n_code, w_param, l_param)
}

unsafe extern "system" fn low_level_keyboard_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code < 0 {
        return CallNextHookEx(null_mut(), n_code, w_param, l_param);
    }

    let msg = w_param as u32;
    let is_key_down = match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => true,
        WM_KEYUP | WM_SYSKEYUP => false,
        _ => return CallNextHookEx(null_mut(), n_code, w_param, l_param),
    };

    let kb = &*(l_param as *const KBDLLHOOKSTRUCT);
    // LLKHF_LOWER_IL_INJECTED (0x02) also marks lower-integrity injected keys.
    const LLKHF_LOWER_IL_INJECTED: u32 = 0x02;
    let is_injected = (kb.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED)) != 0
        || kb.dwExtraInfo == TUNAKEY_EXTRA_INFO;
    if is_injected {
        return CallNextHookEx(null_mut(), n_code, w_param, l_param);
    }

    let event = KeyEvent {
        vk_code: kb.vkCode,
        is_key_down,
        is_injected: false,
        extra_info: kb.dwExtraInfo,
        timestamp_ms: kb.time as u64,
        modifiers_held: input::is_any_modifier_held(),
    };

    let swallow = HOOK_CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ctx) = borrow.as_mut() else {
            return false;
        };

        let vk_idx = kb.vkCode as usize;
        if !is_key_down && vk_idx < ctx.swallow_key_up.len() && ctx.swallow_key_up[vk_idx] {
            ctx.swallow_key_up[vk_idx] = false;
            return true;
        }

        let fg = GetForegroundWindow() as isize;
        if fg != ctx.last_hwnd {
            ctx.last_hwnd = fg;
            ctx.telex.clear();
            ctx.state_machine.reset_sequence();
        }

        // Alt+Z toggles Vietnamese Telex mode (V <-> E).
        if is_key_down
            && kb.vkCode == VK_Z as u32
            && input::is_alt_only_held()
            && ctx.shared.enabled.load(Ordering::Acquire)
        {
            let prev = ctx.shared.ime_enabled.load(Ordering::Acquire);
            ctx.shared.ime_enabled.store(!prev, Ordering::Release);
            ctx.telex.clear();
            if vk_idx < ctx.swallow_key_up.len() {
                ctx.swallow_key_up[vk_idx] = true;
            }
            ctx.shared.post_status(ctx.shared.idle_status());
            return true;
        }

        match ctx.state_machine.process_event(event) {
            HookDecision::TriggerAndSwallow => {
                ctx.telex.clear();
                if !ctx.shared.is_translating.load(Ordering::Acquire) {
                    let _ = ctx.trigger_tx.try_send(());
                }
                return true;
            }
            HookDecision::Swallow => return true,
            HookDecision::PassThrough => {}
        }

        if !is_key_down
            || !ctx.shared.enabled.load(Ordering::Acquire)
            || !ctx.shared.ime_enabled.load(Ordering::Acquire)
            || ctx.shared.is_translating.load(Ordering::Acquire)
        {
            return false;
        }

        if input::is_non_shift_modifier_held() {
            ctx.telex.clear();
            return false;
        }

        if kb.vkCode == VK_BACK as u32 {
            ctx.telex.handle_backspace();
            return false;
        }

        if let Some(ch) = input::vk_to_ascii_letter(kb.vkCode) {
            if let Some(edit) = ctx.telex.push_char(ch) {
                if vk_idx < ctx.swallow_key_up.len() {
                    ctx.swallow_key_up[vk_idx] = true;
                }
                let _ = input::send_telex_edit(edit.backspaces, edit.as_str());
                return true;
            }
            if vk_idx < ctx.swallow_key_up.len() {
                ctx.swallow_key_up[vk_idx] = false;
            }
            return false;
        }

        if !matches!(
            kb.vkCode as u16,
            VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_CAPITAL
        ) {
            ctx.telex.clear();
        }
        false
    });

    if swallow {
        1
    } else {
        CallNextHookEx(null_mut(), n_code, w_param, l_param)
    }
}

struct WindowData {
    shared: Arc<SharedState>,
    tray: Option<TrayManager>,
    taskbar_created_msg: u32,
}

#[cfg(target_pointer_width = "64")]
unsafe fn set_window_user_data(hwnd: HWND, ptr: isize) {
    windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
        hwnd,
        windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
        ptr,
    );
}

#[cfg(target_pointer_width = "32")]
unsafe fn set_window_user_data(hwnd: HWND, ptr: isize) {
    windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongW(
        hwnd,
        windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
        ptr as i32,
    );
}

#[cfg(target_pointer_width = "64")]
unsafe fn get_window_user_data(hwnd: HWND) -> isize {
    windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
        hwnd,
        windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
    )
}

#[cfg(target_pointer_width = "32")]
unsafe fn get_window_user_data(hwnd: HWND) -> isize {
    windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongW(
        hwnd,
        windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
    ) as isize
}

fn toggle_enabled(shared: &Arc<SharedState>, tray: &mut TrayManager) {
    let prev = shared.enabled.load(Ordering::Acquire);
    let next = !prev;
    shared.enabled.store(next, Ordering::Release);
    HOOK_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow_mut().as_mut() {
            ctx.state_machine.set_enabled(next);
            ctx.telex.clear();
        }
    });
    tray.set_status(shared.idle_status());
}

fn toggle_ime(shared: &Arc<SharedState>, tray: &mut TrayManager) {
    let prev = shared.ime_enabled.load(Ordering::Acquire);
    shared.ime_enabled.store(!prev, Ordering::Release);
    HOOK_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow_mut().as_mut() {
            ctx.telex.clear();
        }
    });
    tray.set_status(shared.idle_status());
}

fn reload_config(shared: &Arc<SharedState>, tray: &mut TrayManager) {
    let Some(path) = shared.config_path.as_ref() else {
        return;
    };
    match load_or_create_config(path) {
        Ok(new_cfg) => {
            let win_ms = new_cfg.trigger_window_ms;
            let traditional = new_cfg.telex_traditional_tone;
            shared
                .ime_enabled
                .store(new_cfg.ime_enabled, Ordering::Release);
            if let Ok(mut guard) = shared.config.write() {
                *guard = new_cfg;
            }
            HOOK_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    ctx.state_machine.set_window_ms(win_ms);
                    ctx.telex.set_traditional_tone(traditional);
                    ctx.telex.clear();
                }
            });
            tray.set_status(shared.idle_status());
        }
        Err(err) => {
            tray.set_status(TrayStatus::Error(err));
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(l_param as *const windows_sys::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
        set_window_user_data(hwnd, cs.lpCreateParams as isize);
        return 0;
    }

    let ptr = get_window_user_data(hwnd);
    if ptr == 0 {
        return DefWindowProcW(hwnd, msg, w_param, l_param);
    }
    let data = &mut *(ptr as *mut WindowData);

    if data.taskbar_created_msg != 0 && msg == data.taskbar_created_msg {
        if let Some(tray) = data.tray.as_ref() {
            tray.add_icon();
        }
        return 0;
    }

    match msg {
        WM_APP_UPDATE_STATUS => {
            if l_param != 0 {
                let status = Box::from_raw(l_param as *mut TrayStatus);
                if let Some(tray) = data.tray.as_mut() {
                    tray.set_status(*status);
                }
            }
            0
        }
        WM_TRAY_CALLBACK => {
            let event = l_param as u32;
            match event {
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    let is_enabled = data.shared.enabled.load(Ordering::Acquire);
                    let is_ime = data.shared.ime_enabled.load(Ordering::Acquire);
                    let cmd = data
                        .tray
                        .as_ref()
                        .and_then(|tray| tray.show_context_menu(is_enabled, is_ime));
                    if let Some(cmd) = cmd {
                        match cmd {
                            CMD_TOGGLE_IME => {
                                if let Some(tray) = data.tray.as_mut() {
                                    toggle_ime(&data.shared, tray);
                                }
                            }
                            CMD_TOGGLE_PAUSE => {
                                if let Some(tray) = data.tray.as_mut() {
                                    toggle_enabled(&data.shared, tray);
                                }
                            }
                            CMD_OPEN_CONFIG => {
                                if let Some(path) = data.shared.config_path.as_ref() {
                                    let _ = load_or_create_config(path);
                                    open_file_in_shell(path);
                                }
                            }
                            CMD_RELOAD_CONFIG => {
                                if let Some(tray) = data.tray.as_mut() {
                                    reload_config(&data.shared, tray);
                                }
                            }
                            CMD_QUIT => PostQuitMessage(0),
                            _ => {}
                        }
                    }
                }
                WM_LBUTTONDBLCLK => {
                    if let Some(tray) = data.tray.as_mut() {
                        toggle_enabled(&data.shared, tray);
                    }
                }
                _ => {}
            }
            0
        }
        WM_DESTROY => {
            set_window_user_data(hwnd, 0);
            drop(Box::from_raw(ptr as *mut WindowData));
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

fn run_translation_pipeline(shared: &Arc<SharedState>) {
    if shared
        .is_translating
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let _translating_guard = TranslatingGuard(&shared.is_translating);
    let _trim_guard = TrimWorkingSetOnDrop;

    if !shared.enabled.load(Ordering::Acquire) {
        return;
    }

    let hwnd = shared.hwnd();
    shared.post_status(TrayStatus::Translating);

    // Wait briefly (~300ms) for physical Space/modifiers to be released before SendInput.
    input::wait_for_keys_released(300);

    // Snapshot existing multi-format clipboard data before touching clipboard.
    let snapshot = clipboard::capture_snapshot(hwnd).ok();

    let idle_status = || shared.idle_status();

    let restore_and_deselect = |snap: &Option<clipboard::ClipboardSnapshot>| {
        if let Some(s) = snap {
            let _ = clipboard::restore_snapshot(hwnd, s);
        }
        let _ = input::send_right_arrow();
    };

    // Select current line (Shift+Home), copy (Ctrl+C), and poll GetClipboardSequenceNumber.
    let copied = match input::select_line_and_copy() {
        Ok(updated) => updated,
        Err(err) => {
            restore_and_deselect(&snapshot);
            shared.post_status(TrayStatus::Error(err));
            return;
        }
    };

    if !copied {
        restore_and_deselect(&snapshot);
        shared.post_status(idle_status());
        return;
    }

    let raw_text = match clipboard::read_unicode_text(hwnd) {
        Ok(Some(txt)) => txt,
        Ok(None) => {
            restore_and_deselect(&snapshot);
            shared.post_status(idle_status());
            return;
        }
        Err(err) => {
            restore_and_deselect(&snapshot);
            shared.post_status(TrayStatus::Error(err));
            return;
        }
    };

    let Some(prepared) = text::prepare_line_for_translation(&raw_text) else {
        restore_and_deselect(&snapshot);
        shared.post_status(idle_status());
        return;
    };

    let cfg = match shared.config.read() {
        Ok(guard) => guard.clone(),
        Err(_) => Config::default(),
    };

    let translated = match translator::translate(&cfg, &prepared.text) {
        Ok(res) => res,
        Err(err) => {
            // Never delete user text on network/parse error: restore clipboard and deselect.
            restore_and_deselect(&snapshot);
            shared.post_status(TrayStatus::Error(err.to_string()));
            return;
        }
    };

    let Some(final_text) = text::format_translated_line(&prepared.leading_ws, &translated) else {
        restore_and_deselect(&snapshot);
        shared.post_status(TrayStatus::Error("Empty translation".to_string()));
        return;
    };

    if let Err(err) = clipboard::write_unicode_text(hwnd, &final_text) {
        restore_and_deselect(&snapshot);
        shared.post_status(TrayStatus::Error(err));
        return;
    }

    if let Err(err) = input::send_ctrl_v() {
        restore_and_deselect(&snapshot);
        shared.post_status(TrayStatus::Error(err));
        return;
    }

    // Give target app 100ms to read clipboard before restoring the prior snapshot.
    thread::sleep(Duration::from_millis(100));
    if let Some(s) = &snapshot {
        let _ = clipboard::restore_snapshot(hwnd, s);
    }

    shared.post_status(shared.idle_status());
}

fn acquire_single_instance_mutex() -> Option<MutexGuardHandle> {
    let name = encode_wide_null(r"Local\TunaKeySingleInstanceMutex");
    let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return None;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(handle);
        }
        return None;
    }
    Some(MutexGuardHandle(handle))
}

fn main() {
    let Some(_instance_mutex) = acquire_single_instance_mutex() else {
        return;
    };

    let config_path = config_path_next_to_exe();
    let (initial_cfg, startup_error) = match config_path.as_ref() {
        Some(path) => match load_or_create_config(path) {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some(e)),
        },
        None => (Config::default(), None),
    };

    let shared = Arc::new(SharedState {
        config_path,
        config: RwLock::new(initial_cfg.clone()),
        enabled: AtomicBool::new(true),
        ime_enabled: AtomicBool::new(initial_cfg.ime_enabled),
        is_translating: AtomicBool::new(false),
        hwnd_raw: AtomicIsize::new(0),
    });

    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(null()) };
    let class_name = encode_wide_null("TunaKeyHiddenTrayWindow");
    let window_title = encode_wide_null("TunaKey");

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: null_mut(),
    };

    if unsafe { RegisterClassExW(&wc) } == 0 {
        return;
    }

    let taskbar_msg_name = encode_wide_null("TaskbarCreated");
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(taskbar_msg_name.as_ptr()) };

    let win_data = Box::new(WindowData {
        shared: Arc::clone(&shared),
        tray: None,
        taskbar_created_msg,
    });
    let raw_win_data = Box::into_raw(win_data);

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            window_title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            raw_win_data as *const core::ffi::c_void,
        )
    };

    if hwnd.is_null() {
        unsafe {
            drop(Box::from_raw(raw_win_data));
        }
        return;
    }

    shared.hwnd_raw.store(hwnd as isize, Ordering::Release);
    unsafe {
        let mut tray = TrayManager::new(hwnd, shared.idle_status());
        if let Some(err) = startup_error {
            tray.set_status(TrayStatus::Error(err));
        }
        (*raw_win_data).tray = Some(tray);
    }

    let (trigger_tx, trigger_rx) = mpsc::sync_channel::<()>(1);
    let worker_shared = Arc::clone(&shared);
    let _worker = thread::Builder::new()
        .name("tk-worker".to_string())
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || {
            while trigger_rx.recv().is_ok() {
                run_translation_pipeline(&worker_shared);
            }
        });

    let initial_fg = unsafe { GetForegroundWindow() } as isize;
    HOOK_CTX.with(|cell| {
        *cell.borrow_mut() = Some(HookContext {
            state_machine: TripleSpaceStateMachine::new(initial_cfg.trigger_window_ms),
            telex: TelexEngine::new(initial_cfg.telex_traditional_tone),
            swallow_key_up: [false; 256],
            last_hwnd: initial_fg,
            trigger_tx,
            shared: Arc::clone(&shared),
        });
    });

    let hook =
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), hinstance, 0) };
    let _hook_guard = HookGuard(hook);
    let mouse_hook =
        unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), hinstance, 0) };
    let _mouse_hook_guard = HookGuard(mouse_hook);
    if hook.is_null() {
        shared.post_status(TrayStatus::Error(
            "Failed to install keyboard hook".to_string(),
        ));
    }

    trim_working_set();

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        DestroyWindow(hwnd);
    }

    HOOK_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
}
