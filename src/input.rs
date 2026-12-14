use crate::clipboard;
use crate::state_machine::TUNAKEY_EXTRA_INFO;
use std::mem::{size_of, zeroed};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    VIRTUAL_KEY, VK_BACK, VK_C, VK_CAPITAL, VK_CONTROL, VK_HOME, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
    VK_LWIN, VK_MENU, VK_RCONTROL, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE,
    VK_V,
};

const KEY_RELEASE_POLL_MS: u64 = 5;
const CLIPBOARD_POLL_INTERVAL_MS: u64 = 5;
const CLIPBOARD_POLL_TIMEOUT_MS: u64 = 150;
const TELEX_INPUT_BATCH: usize = 128;

const WATCHED_KEYS: &[VIRTUAL_KEY] = &[
    VK_SPACE,
    VK_SHIFT,
    VK_LSHIFT,
    VK_RSHIFT,
    VK_CONTROL,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_MENU,
    VK_LMENU,
    VK_RMENU,
    VK_LWIN,
    VK_RWIN,
];

pub fn is_any_modifier_held() -> bool {
    let modifier_vks = [
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ];
    modifier_vks
        .iter()
        .any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0)
}

pub fn is_non_shift_modifier_held() -> bool {
    let vks = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ];
    vks.iter()
        .any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0)
}

pub fn is_alt_only_held() -> bool {
    let alt = [VK_MENU, VK_LMENU, VK_RMENU]
        .iter()
        .any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0);
    let others = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LWIN,
        VK_RWIN,
    ]
    .iter()
    .any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0);
    alt && !others
}

pub fn vk_to_ascii_letter(vk: u32) -> Option<char> {
    if !(0x41..=0x5A).contains(&vk) {
        return None;
    }
    let shift = [VK_SHIFT, VK_LSHIFT, VK_RSHIFT]
        .iter()
        .any(|&k| unsafe { GetAsyncKeyState(k as i32) } < 0);
    let caps = (unsafe { GetKeyState(VK_CAPITAL as i32) } & 0x0001) != 0;
    let upper = shift ^ caps;
    let base = (vk as u8) as char;
    Some(if upper {
        base
    } else {
        base.to_ascii_lowercase()
    })
}

fn make_unicode_input(unit: u16, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: unit,
                dwFlags: if key_up {
                    KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                } else {
                    KEYEVENTF_UNICODE
                },
                time: 0,
                dwExtraInfo: TUNAKEY_EXTRA_INFO,
            },
        },
    }
}

/// Sends `backspaces` `VK_BACK` down+up events cleanly before `KEYEVENTF_UNICODE`
/// down+up events for `text`, all tagged with `TUNAKEY_EXTRA_INFO`, using a
/// zero-allocation stack buffer.
pub fn send_telex_edit(backspaces: usize, text: &str) -> Result<(), String> {
    let mut buf: [INPUT; TELEX_INPUT_BATCH] = unsafe { zeroed() };
    let mut count = 0usize;

    let bs_down = make_key_input(VK_BACK, false, false);
    let bs_up = make_key_input(VK_BACK, true, false);
    for _ in 0..backspaces {
        if count + 2 > buf.len() {
            dispatch_inputs(&buf[..count])?;
            count = 0;
        }
        buf[count] = bs_down;
        buf[count + 1] = bs_up;
        count += 2;
    }
    if count > 0 {
        dispatch_inputs(&buf[..count])?;
        count = 0;
    }

    for unit in text.encode_utf16() {
        if count + 2 > buf.len() {
            dispatch_inputs(&buf[..count])?;
            count = 0;
        }
        buf[count] = make_unicode_input(unit, false);
        buf[count + 1] = make_unicode_input(unit, true);
        count += 2;
    }

    if count > 0 {
        dispatch_inputs(&buf[..count])?;
    }
    Ok(())
}

/// Polls `GetAsyncKeyState` until `VK_SPACE` and modifier keys are released,
/// or until `timeout_ms` (~300ms) elapses.
pub fn wait_for_keys_released(timeout_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let any_down = WATCHED_KEYS
            .iter()
            .any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0);
        if !any_down || Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(KEY_RELEASE_POLL_MS));
    }
}

fn make_key_input(vk: VIRTUAL_KEY, key_up: bool, extended: bool) -> INPUT {
    let mut flags = 0u32;
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;

    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: TUNAKEY_EXTRA_INFO,
            },
        },
    }
}

fn dispatch_inputs(inputs: &[INPUT]) -> Result<(), String> {
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(format!(
            "SendInput sent {sent} of {} events",
            inputs.len()
        ));
    }
    Ok(())
}

pub fn send_shift_home() -> Result<(), String> {
    let inputs = [
        make_key_input(VK_SHIFT, false, false),
        make_key_input(VK_HOME, false, true),
        make_key_input(VK_HOME, true, true),
        make_key_input(VK_SHIFT, true, false),
    ];
    dispatch_inputs(&inputs)
}

pub fn send_ctrl_c() -> Result<(), String> {
    let inputs = [
        make_key_input(VK_CONTROL, false, false),
        make_key_input(VK_C, false, false),
        make_key_input(VK_C, true, false),
        make_key_input(VK_CONTROL, true, false),
    ];
    dispatch_inputs(&inputs)
}

pub fn send_ctrl_v() -> Result<(), String> {
    let inputs = [
        make_key_input(VK_CONTROL, false, false),
        make_key_input(VK_V, false, false),
        make_key_input(VK_V, true, false),
        make_key_input(VK_CONTROL, true, false),
    ];
    dispatch_inputs(&inputs)
}

pub fn send_right_arrow() -> Result<(), String> {
    let inputs = [
        make_key_input(VK_RIGHT, false, true),
        make_key_input(VK_RIGHT, true, true),
    ];
    dispatch_inputs(&inputs)
}

/// Sends `Shift+Home` then `Ctrl+C`, and polls `GetClipboardSequenceNumber()`
/// every 5ms (up to 150ms) until the clipboard updates. Returns `true` if updated.
pub fn select_line_and_copy() -> Result<bool, String> {
    let seq_before = clipboard::sequence_number();
    send_shift_home()?;
    // Give target window (e.g. Electron/browsers) a brief moment to process selection.
    thread::sleep(Duration::from_millis(10));
    send_ctrl_c()?;

    let deadline = Instant::now() + Duration::from_millis(CLIPBOARD_POLL_TIMEOUT_MS);
    loop {
        if clipboard::sequence_number() != seq_before {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(CLIPBOARD_POLL_INTERVAL_MS));
    }
}
