//! Conflict-free global hotkeys via `RegisterHotKey` and mouse side buttons via `WH_MOUSE_LL` (PRD §10.2). Owner: WS-2.
//!
//! A dedicated thread owns the registrations, the low-level mouse hook, and the `WM_HOTKEY` loop.
//! Bare `Esc` (or any keyboard combo without a modifier, other than `PrintScreen`) is rejected as
//! `Invalid`: Snipa never intercepts unmodified keys globally (PRD §5.6). Mouse side buttons
//! (`Mouse4` / `Mouse5`) are allowed with or without modifiers.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

use parking_lot::Mutex;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, HWND_MESSAGE,
    MSG, MSLLHOOKSTRUCT, WH_MOUSE_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_HOTKEY, WM_XBUTTONDOWN,
    WM_XBUTTONUP, WNDCLASSEXW,
};

use crate::ipc::{HotkeyAction, HotkeyMap, HotkeyState, HotkeyStatus, MAX_WINDOWS};

pub type HotkeySink = Arc<dyn Fn(HotkeyAction) + Send + Sync>;

/// `MOD_ALT`.
pub const MOD_ALT: u32 = 0x0001;
/// `MOD_CONTROL`.
pub const MOD_CTRL: u32 = 0x0002;
/// `MOD_SHIFT`.
pub const MOD_SHIFT: u32 = 0x0004;
/// `MOD_WIN`.
pub const MOD_WIN: u32 = 0x0008;
/// Held keys do not re-fire the hotkey.
const MOD_NOREPEAT: u32 = 0x4000;

const VK_XBUTTON1: u32 = 0x05;
const VK_XBUTTON2: u32 = 0x06;
const VK_SNAPSHOT: u32 = 0x2C;

fn allows_bare(vk: u32) -> bool {
    matches!(vk, VK_SNAPSHOT | VK_XBUTTON1 | VK_XBUTTON2)
}

fn is_mouse_combo(combo: Combo) -> bool {
    matches!(combo.vk, VK_XBUTTON1 | VK_XBUTTON2)
}

/// A parsed combo. `modifiers` uses the Win32 `MOD_*` bits; `vk` is a virtual-key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Combo {
    pub modifiers: u32,
    pub vk: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ComboError {
    #[error("empty combo")]
    Empty,
    #[error("unknown key `{0}`")]
    UnknownKey(String),
    #[error("a global hotkey needs at least one modifier (Ctrl, Alt, Shift or Win)")]
    NoModifier,
}

/// Canonical key names. The first entry for a virtual key is the one `format_combo` prints.
const NAMED_KEYS: &[(&str, u32)] = &[
    ("Space", 0x20),
    ("Esc", 0x1B),
    ("Enter", 0x0D),
    ("Tab", 0x09),
    ("PrintScreen", VK_SNAPSHOT),
    ("Mouse4", VK_XBUTTON1),
    ("Mouse5", VK_XBUTTON2),
    ("Up", 0x26),
    ("Down", 0x28),
    ("Left", 0x25),
    ("Right", 0x27),
    ("Home", 0x24),
    ("End", 0x23),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("Insert", 0x2D),
    ("Delete", 0x2E),
    ("Backspace", 0x08),
    ("Pause", 0x13),
    (";", 0xBA),
    ("=", 0xBB),
    (",", 0xBC),
    ("-", 0xBD),
    (".", 0xBE),
    ("/", 0xBF),
    ("`", 0xC0),
    ("[", 0xDB),
    ("\\", 0xDC),
    ("]", 0xDD),
    ("'", 0xDE),
];

/// Accepted spellings that are not canonical (compared lower-case).
const KEY_ALIASES: &[(&str, u32)] = &[
    ("escape", 0x1B),
    ("return", 0x0D),
    ("spacebar", 0x20),
    ("prtsc", VK_SNAPSHOT),
    ("prtscn", VK_SNAPSHOT),
    ("prntscrn", VK_SNAPSHOT),
    ("printscr", VK_SNAPSHOT),
    ("print", VK_SNAPSHOT),
    ("snapshot", VK_SNAPSHOT),
    ("arrowup", 0x26),
    ("arrowdown", 0x28),
    ("arrowleft", 0x25),
    ("arrowright", 0x27),
    ("pgup", 0x21),
    ("pgdn", 0x22),
    ("pgdown", 0x22),
    ("ins", 0x2D),
    ("del", 0x2E),
    ("back", 0x08),
    ("break", 0x13),
    ("semicolon", 0xBA),
    ("plus", 0xBB),
    ("+", 0xBB),
    ("equals", 0xBB),
    ("comma", 0xBC),
    ("minus", 0xBD),
    ("period", 0xBE),
    ("dot", 0xBE),
    ("slash", 0xBF),
    ("backtick", 0xC0),
    ("grave", 0xC0),
    ("backslash", 0xDC),
    ("quote", 0xDE),
    ("xbutton1", VK_XBUTTON1),
    ("xbutton2", VK_XBUTTON2),
    ("mb4", VK_XBUTTON1),
    ("mb5", VK_XBUTTON2),
    ("mouseback", VK_XBUTTON1),
    ("mouseforward", VK_XBUTTON2),
];

fn modifier_bit(token: &str) -> Option<u32> {
    match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "ctl" => Some(MOD_CTRL),
        "alt" | "option" => Some(MOD_ALT),
        "shift" => Some(MOD_SHIFT),
        "win" | "windows" | "super" | "meta" | "cmd" => Some(MOD_WIN),
        _ => None,
    }
}

fn key_vk(token: &str) -> Option<u32> {
    let lower = token.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    if bytes.len() == 1 {
        let c = bytes[0];
        if c.is_ascii_lowercase() {
            return Some(u32::from(c.to_ascii_uppercase()));
        }
        if c.is_ascii_digit() {
            return Some(u32::from(c));
        }
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) && !lower[1..].starts_with('0') {
            return Some(0x70 + n - 1);
        }
    }
    if let Some(n) = lower.strip_prefix("num").and_then(|n| n.parse::<u32>().ok()) {
        if n <= 9 && lower.len() == 4 {
            return Some(0x60 + n);
        }
    }
    if let Some(hex) = lower.strip_prefix("vk_0x") {
        return u32::from_str_radix(hex, 16).ok().filter(|v| (1..=0xFE).contains(v));
    }
    NAMED_KEYS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&lower))
        .or_else(|| KEY_ALIASES.iter().find(|(name, _)| *name == lower))
        .map(|&(_, vk)| vk)
}

fn key_name(vk: u32) -> String {
    match vk {
        0x41..=0x5A | 0x30..=0x39 => char::from(vk as u8).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        _ => NAMED_KEYS
            .iter()
            .find(|&&(_, v)| v == vk)
            .map(|&(name, _)| name.to_string())
            .unwrap_or_else(|| format!("VK_0x{vk:02X}")),
    }
}

/// Parse `Ctrl+Alt+N`, `Ctrl+Shift+S`, `Ctrl+Alt+Esc`, `Ctrl+Alt+Space`, `PrintScreen`,
/// `Ctrl+Alt+Shift+1`, `Win+Shift+F2` ... Case-insensitive, order-insensitive modifiers.
pub fn parse_combo(combo: &str) -> Result<Combo, ComboError> {
    let text = combo.trim();
    if text.is_empty() {
        return Err(ComboError::Empty);
    }
    // `Ctrl++` binds the plus key: a trailing `++` (or a lone `+`) is the key, not a separator.
    let (head, plus_key) = if text == "+" {
        ("", true)
    } else if let Some(head) = text.strip_suffix("++") {
        (head, true)
    } else {
        (text, false)
    };

    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;
    let tokens = head.split('+').map(str::trim).filter(|_| !head.is_empty());
    for token in tokens.chain(plus_key.then_some("+")) {
        if token.is_empty() {
            return Err(ComboError::Empty);
        }
        if let Some(bit) = modifier_bit(token) {
            modifiers |= bit;
        } else if vk.is_some() {
            // Two non-modifier keys cannot form one hotkey.
            return Err(ComboError::UnknownKey(token.to_string()));
        } else {
            vk = Some(key_vk(token).ok_or_else(|| ComboError::UnknownKey(token.to_string()))?);
        }
    }
    let vk = vk.ok_or(ComboError::Empty)?;
    if modifiers == 0 && !allows_bare(vk) {
        return Err(ComboError::NoModifier);
    }
    Ok(Combo { modifiers, vk })
}

/// Canonical text form: modifiers in `Ctrl+Alt+Shift+Win` order, then the key.
pub fn format_combo(combo: &Combo) -> String {
    let mut out = String::new();
    for (bit, name) in [(MOD_CTRL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
        if combo.modifiers & bit != 0 {
            out.push_str(name);
            out.push('+');
        }
    }
    out.push_str(&key_name(combo.vk));
    out
}

/// Every action in a map with its combo string, in display order.
pub fn actions_of(map: &HotkeyMap) -> Vec<(HotkeyAction, String)> {
    let slot = |list: &[String], i: usize| list.get(i).cloned().unwrap_or_default();
    let mut out = vec![
        (HotkeyAction::ClassicSnip, map.classic_snip.clone()),
        (HotkeyAction::NewWindow, map.new_window.clone()),
        (HotkeyAction::CaptureAll, map.capture_all.clone()),
    ];
    for i in 0..MAX_WINDOWS {
        out.push((HotkeyAction::CaptureWindow(i as u8 + 1), slot(&map.capture_window, i)));
    }
    for i in 0..MAX_WINDOWS {
        out.push((HotkeyAction::RecordWindow(i as u8 + 1), slot(&map.record_window, i)));
    }
    out.push((HotkeyAction::QuickContextFocus, map.quick_context_focus.clone()));
    out.push((HotkeyAction::TogglePanel, map.toggle_panel.clone()));
    out.push((HotkeyAction::CloseWindow, map.close_window.clone()));
    out
}

/// Write `combo` into the map slot for `action`.
pub fn set_action(map: &mut HotkeyMap, action: HotkeyAction, combo: &str) {
    fn set_slot(list: &mut Vec<String>, slot: u8, combo: &str) {
        let slot = slot as usize;
        if !(1..=MAX_WINDOWS).contains(&slot) {
            return;
        }
        if list.len() < MAX_WINDOWS {
            list.resize(MAX_WINDOWS, String::new());
        }
        list[slot - 1] = combo.to_string();
    }
    match action {
        HotkeyAction::ClassicSnip => map.classic_snip = combo.to_string(),
        HotkeyAction::NewWindow => map.new_window = combo.to_string(),
        HotkeyAction::CaptureAll => map.capture_all = combo.to_string(),
        HotkeyAction::CaptureWindow(slot) => set_slot(&mut map.capture_window, slot, combo),
        HotkeyAction::RecordWindow(slot) => set_slot(&mut map.record_window, slot, combo),
        HotkeyAction::QuickContextFocus => map.quick_context_focus = combo.to_string(),
        HotkeyAction::TogglePanel => map.toggle_panel = combo.to_string(),
        HotkeyAction::CloseWindow => map.close_window = combo.to_string(),
    }
}

/// Alternatives the conflict scanner probes for `action`, best first. The first entry is the
/// default binding, except for classic snip where `PrintScreen` is preferred (PRD §10.2).
pub fn candidates(action: HotkeyAction) -> Vec<String> {
    let fixed = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match action {
        HotkeyAction::ClassicSnip => {
            fixed(&["PrintScreen", "Ctrl+Shift+S", "Ctrl+Alt+S", "Ctrl+Alt+Shift+S", "Alt+Shift+S", "Ctrl+Alt+F12"])
        }
        HotkeyAction::NewWindow => {
            fixed(&["Ctrl+Alt+N", "Ctrl+Alt+Shift+N", "Alt+Shift+N", "Ctrl+Alt+W", "Ctrl+Alt+Insert"])
        }
        HotkeyAction::CaptureAll => {
            fixed(&["Ctrl+Alt+Space", "Ctrl+Alt+Shift+Space", "Ctrl+Alt+A", "Ctrl+Alt+Shift+A", "Ctrl+Alt+Enter"])
        }
        HotkeyAction::CaptureWindow(n) => vec![
            format!("Ctrl+Alt+{n}"),
            format!("Alt+Shift+{n}"),
            format!("Ctrl+Alt+F{n}"),
            format!("Ctrl+Shift+F{n}"),
            format!("Ctrl+Alt+Num{n}"),
        ],
        HotkeyAction::RecordWindow(n) => vec![
            format!("Ctrl+Alt+Shift+{n}"),
            format!("Ctrl+Alt+Shift+F{n}"),
            format!("Alt+Shift+F{n}"),
            format!("Ctrl+Alt+Shift+Num{n}"),
        ],
        HotkeyAction::QuickContextFocus => fixed(&["Ctrl+K", "Ctrl+Alt+K", "Ctrl+Shift+K", "Alt+K", "Ctrl+;"]),
        HotkeyAction::TogglePanel => {
            fixed(&["Ctrl+Alt+H", "Ctrl+Alt+Shift+H", "Alt+Shift+H", "Ctrl+Alt+P", "Ctrl+Alt+Shift+P"])
        }
        HotkeyAction::CloseWindow => {
            fixed(&["Ctrl+Alt+Esc", "Shift+Esc", "Ctrl+Alt+Shift+Esc", "Ctrl+Alt+Backspace", "Ctrl+Alt+X"])
        }
    }
}

/// Stable `RegisterHotKey` id of an action (application ids live in 0x0000..=0xBFFF).
fn action_id(action: HotkeyAction) -> i32 {
    match action {
        HotkeyAction::ClassicSnip => 1,
        HotkeyAction::NewWindow => 2,
        HotkeyAction::CaptureAll => 3,
        HotkeyAction::CaptureWindow(n) => 10 + i32::from(n),
        HotkeyAction::RecordWindow(n) => 30 + i32::from(n),
        HotkeyAction::QuickContextFocus => 50,
        HotkeyAction::TogglePanel => 51,
        HotkeyAction::CloseWindow => 52,
    }
}

fn action_of_id(id: i32) -> Option<HotkeyAction> {
    match id {
        1 => Some(HotkeyAction::ClassicSnip),
        2 => Some(HotkeyAction::NewWindow),
        3 => Some(HotkeyAction::CaptureAll),
        11..=29 => Some(HotkeyAction::CaptureWindow((id - 10) as u8)),
        31..=49 => Some(HotkeyAction::RecordWindow((id - 30) as u8)),
        50 => Some(HotkeyAction::QuickContextFocus),
        51 => Some(HotkeyAction::TogglePanel),
        52 => Some(HotkeyAction::CloseWindow),
        _ => None,
    }
}

const PROBE_ID: i32 = 0x7000;

/// The OS side of registration, abstracted so the diff / conflict logic is unit-testable.
trait Registrar {
    fn register(&mut self, id: i32, combo: Combo) -> bool;
    fn unregister(&mut self, id: i32);
}

struct Win32Registrar {
    hwnd: HWND,
    mouse_hook: Option<HHOOK>,
    mouse_bindings: HashMap<i32, Combo>,
    swallowed_xbuttons: u32,
}

impl Win32Registrar {
    fn new(hwnd: HWND) -> Self {
        Self { hwnd, mouse_hook: None, mouse_bindings: HashMap::new(), swallowed_xbuttons: 0 }
    }
}

impl Registrar for Win32Registrar {
    fn register(&mut self, id: i32, combo: Combo) -> bool {
        if is_mouse_combo(combo) {
            if id == PROBE_ID {
                return true;
            }
            self.mouse_bindings.insert(id, combo);
            if self.mouse_hook.is_none() {
                match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0) } {
                    Ok(hook) => self.mouse_hook = Some(hook),
                    Err(err) => {
                        tracing::warn!(?err, "failed to install WH_MOUSE_LL hook");
                        self.mouse_bindings.remove(&id);
                        return false;
                    }
                }
            }
            return true;
        }
        let flags = HOT_KEY_MODIFIERS(combo.modifiers | MOD_NOREPEAT);
        unsafe { RegisterHotKey(Some(self.hwnd), id, flags, combo.vk).is_ok() }
    }

    fn unregister(&mut self, id: i32) {
        if id == PROBE_ID {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
            }
            return;
        }
        if self.mouse_bindings.remove(&id).is_some() {
            if self.mouse_bindings.is_empty() {
                if let Some(hook) = self.mouse_hook.take() {
                    unsafe {
                        let _ = UnhookWindowsHookEx(hook);
                    }
                }
                self.swallowed_xbuttons = 0;
            }
            return;
        }
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), id);
        }
    }
}

/// What Snipa currently holds.
#[derive(Default)]
struct Table {
    registered: HashMap<HotkeyAction, Combo>,
    quick_context: Option<Combo>,
    statuses: Vec<HotkeyStatus>,
}

enum Want {
    Unbound,
    Invalid,
    OnDemand,
    Bind(Combo),
    /// An earlier action in the same map already uses this combo.
    Duplicate(Combo),
}

impl Table {
    fn holds(&self, combo: Combo) -> bool {
        self.quick_context == Some(combo) || self.registered.values().any(|c| *c == combo)
    }

    fn is_free(&self, reg: &mut dyn Registrar, combo: Combo) -> bool {
        if self.holds(combo) {
            return false;
        }
        let free = reg.register(PROBE_ID, combo);
        if free {
            reg.unregister(PROBE_ID);
        }
        free
    }

    fn probe(&self, reg: &mut dyn Registrar, combo: &str) -> HotkeyState {
        if combo.trim().is_empty() {
            return HotkeyState::Unbound;
        }
        match parse_combo(combo) {
            Err(_) => HotkeyState::Invalid,
            Ok(c) if self.holds(c) => HotkeyState::Registered,
            Ok(c) if self.is_free(reg, c) => HotkeyState::Unbound,
            Ok(_) => HotkeyState::Conflict,
        }
    }

    fn apply(&mut self, reg: &mut dyn Registrar, map: &HotkeyMap) -> Vec<HotkeyStatus> {
        let entries = actions_of(map);
        let mut wanted: HashSet<Combo> = HashSet::new();
        let wants: Vec<Want> = entries
            .iter()
            .map(|(action, text)| {
                if text.trim().is_empty() {
                    return Want::Unbound;
                }
                match parse_combo(text) {
                    Err(_) => Want::Invalid,
                    Ok(c) if !wanted.insert(c) => Want::Duplicate(c),
                    Ok(_) if *action == HotkeyAction::QuickContextFocus => Want::OnDemand,
                    Ok(c) => Want::Bind(c),
                }
            })
            .collect();

        // Release everything that changed first, so two actions can swap combos in one apply.
        let keep: HashMap<HotkeyAction, Combo> = entries
            .iter()
            .zip(&wants)
            .filter_map(|((action, _), want)| match want {
                Want::Bind(c) => Some((*action, *c)),
                _ => None,
            })
            .collect();
        let stale: Vec<HotkeyAction> =
            self.registered.iter().filter(|(a, c)| keep.get(a) != Some(c)).map(|(a, _)| *a).collect();
        for action in stale {
            reg.unregister(action_id(action));
            self.registered.remove(&action);
        }

        let mut suggested: HashSet<Combo> = HashSet::new();
        let mut statuses = Vec::with_capacity(entries.len());
        for ((action, text), want) in entries.iter().zip(&wants) {
            let (state, conflict) = match want {
                Want::Unbound => (HotkeyState::Unbound, None),
                Want::Invalid => (HotkeyState::Invalid, None),
                Want::OnDemand => (HotkeyState::OnDemand, None),
                Want::Duplicate(c) => (HotkeyState::Conflict, Some(*c)),
                Want::Bind(c) => {
                    if self.registered.get(action) == Some(c) {
                        (HotkeyState::Registered, None)
                    } else if self.quick_context != Some(*c) && reg.register(action_id(*action), *c) {
                        self.registered.insert(*action, *c);
                        (HotkeyState::Registered, None)
                    } else {
                        (HotkeyState::Conflict, Some(*c))
                    }
                }
            };
            let suggestion = conflict.and_then(|_| {
                let free = candidates(*action)
                    .into_iter()
                    .filter_map(|text| parse_combo(&text).ok())
                    .find(|c| !wanted.contains(c) && !suggested.contains(c) && self.is_free(reg, *c))?;
                suggested.insert(free);
                Some(format_combo(&free))
            });
            statuses.push(HotkeyStatus { action: *action, combo: text.clone(), state, suggestion });
        }
        self.statuses = statuses.clone();
        statuses
    }

    fn resolve_first_run(&mut self, reg: &mut dyn Registrar, map: &mut HotkeyMap) -> Vec<HotkeyStatus> {
        // Drop our own registrations so every probe below sees only other applications.
        for (action, _) in self.registered.drain() {
            reg.unregister(action_id(action));
        }
        let print_screen = Combo { modifiers: 0, vk: VK_SNAPSHOT };
        let default_classic = Combo { modifiers: MOD_CTRL | MOD_SHIFT, vk: u32::from(b'S') };
        let mut taken: HashSet<Combo> = self.quick_context.into_iter().collect();

        for (action, text) in actions_of(map) {
            if text.trim().is_empty() {
                continue;
            }
            let current = parse_combo(&text).ok();
            let mut order: Vec<Combo> = Vec::new();
            // Classic snip takes over PrintScreen when it is free, unless the user chose
            // something other than the stock binding.
            if action == HotkeyAction::ClassicSnip && current.is_none_or(|c| c == default_classic) {
                order.push(print_screen);
            }
            order.extend(current);
            order.extend(candidates(action).iter().filter_map(|t| parse_combo(t).ok()));

            let mut tried: HashSet<Combo> = HashSet::new();
            let pick = order
                .into_iter()
                .filter(|c| tried.insert(*c))
                .find(|c| !taken.contains(c) && self.is_free(reg, *c));
            if let Some(combo) = pick {
                taken.insert(combo);
                if current != Some(combo) {
                    set_action(map, action, &format_combo(&combo));
                }
            }
        }
        self.apply(reg, map)
    }

    fn set_quick_context_active(&mut self, reg: &mut dyn Registrar, combo: &str, active: bool) -> HotkeyState {
        let id = action_id(HotkeyAction::QuickContextFocus);
        let parsed = if combo.trim().is_empty() { None } else { Some(parse_combo(combo)) };
        if !active || !matches!(parsed, Some(Ok(_))) {
            if self.quick_context.take().is_some() {
                reg.unregister(id);
            }
            return match parsed {
                None => HotkeyState::Unbound,
                Some(Err(_)) => HotkeyState::Invalid,
                Some(Ok(_)) => HotkeyState::OnDemand,
            };
        }
        let Some(Ok(combo)) = parsed else { return HotkeyState::Invalid };
        if self.quick_context == Some(combo) {
            return HotkeyState::Registered;
        }
        if self.quick_context.take().is_some() {
            reg.unregister(id);
        }
        if reg.register(id, combo) {
            self.quick_context = Some(combo);
            HotkeyState::Registered
        } else {
            HotkeyState::Conflict
        }
    }

    fn clear(&mut self, reg: &mut dyn Registrar) {
        for (action, _) in self.registered.drain() {
            reg.unregister(action_id(action));
        }
        if self.quick_context.take().is_some() {
            reg.unregister(action_id(HotkeyAction::QuickContextFocus));
        }
    }
}

struct ThreadState {
    table: Table,
    registrar: Win32Registrar,
    sink: HotkeySink,
}

thread_local! {
    static STATE: RefCell<Option<ThreadState>> = const { RefCell::new(None) };
}

type Job = Box<dyn FnOnce(&mut ThreadState) + Send>;

const WM_RUN_JOBS: u32 = WM_APP + 1;
const WM_STOP: u32 = WM_APP + 2;
const WM_MOUSE_HOTKEY: u32 = WM_APP + 3;

struct Inner {
    thread_id: u32,
    hwnd: isize,
    jobs: Mutex<Sender<Job>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Inner {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    fn stop(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_STOP, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Handle to the hotkey thread. Cheap to clone.
#[derive(Clone)]
pub struct HotkeyManager {
    inner: Arc<Inner>,
}

impl HotkeyManager {
    pub fn start(sink: HotkeySink) -> anyhow::Result<Self> {
        let (ready_tx, ready_rx) = channel::<anyhow::Result<(u32, isize)>>();
        let (jobs_tx, jobs_rx) = channel::<Job>();
        let join = std::thread::Builder::new()
            .name("snipa-hotkeys".into())
            .spawn(move || hotkey_thread(sink, jobs_rx, ready_tx))?;
        let (thread_id, hwnd) = ready_rx.recv().map_err(|_| anyhow::anyhow!("hotkey thread exited during start"))??;
        Ok(Self {
            inner: Arc::new(Inner { thread_id, hwnd, jobs: Mutex::new(jobs_tx), join: Mutex::new(Some(join)) }),
        })
    }

    /// Run `f` on the hotkey thread and return its result; `None` once the thread has stopped.
    /// Calls made from the sink (already on the hotkey thread) run inline.
    fn call<R: Send + 'static>(&self, f: impl FnOnce(&mut ThreadState) -> R + Send + 'static) -> Option<R> {
        if unsafe { GetCurrentThreadId() } == self.inner.thread_id {
            return STATE.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f));
        }
        let (tx, rx) = channel::<R>();
        let job: Job = Box::new(move |state| {
            let _ = tx.send(f(state));
        });
        self.inner.jobs.lock().send(job).ok()?;
        unsafe { PostMessageW(Some(self.inner.hwnd()), WM_RUN_JOBS, WPARAM(0), LPARAM(0)).ok()? };
        rx.recv().ok()
    }

    /// Is `combo` free right now? Registers and immediately unregisters a throwaway id.
    /// A combo Snipa itself currently holds reports `Registered`; a free one reports `Unbound`
    /// (nobody has it), one owned by another application `Conflict`, an unparsable one `Invalid`.
    pub fn probe(&self, combo: &str) -> HotkeyState {
        let text = combo.to_string();
        self.call(move |s| s.table.probe(&mut s.registrar, &text)).unwrap_or_else(|| match parse_combo(combo) {
            Ok(_) => HotkeyState::Unbound,
            Err(ComboError::Empty) => HotkeyState::Unbound,
            Err(_) => HotkeyState::Invalid,
        })
    }

    /// Replace all registrations with `map`. `quick_context_focus` is validated but not
    /// registered (state `OnDemand`). Conflicts carry a free `suggestion` when one exists.
    pub fn apply(&self, map: &HotkeyMap) -> Vec<HotkeyStatus> {
        let map = map.clone();
        self.call(move |s| s.table.apply(&mut s.registrar, &map)).unwrap_or_default()
    }

    /// First-run scan: for every conflicting binding pick the first free candidate (e.g.
    /// `PrintScreen` then `Ctrl+Shift+S` for classic snip), write it into `map`, then `apply`.
    pub fn resolve_first_run(&self, map: &mut HotkeyMap) -> Vec<HotkeyStatus> {
        let mut working = map.clone();
        let result = self.call(move |s| {
            let statuses = s.table.resolve_first_run(&mut s.registrar, &mut working);
            (working, statuses)
        });
        match result {
            Some((resolved, statuses)) => {
                *map = resolved;
                statuses
            }
            None => Vec::new(),
        }
    }

    /// Register / unregister the Quick-Context focus hotkey (active only during the countdown).
    pub fn set_quick_context_active(&self, combo: &str, active: bool) -> HotkeyState {
        let text = combo.to_string();
        self.call(move |s| s.table.set_quick_context_active(&mut s.registrar, &text, active))
            .unwrap_or(HotkeyState::Invalid)
    }

    /// Last result of `apply`.
    pub fn statuses(&self) -> Vec<HotkeyStatus> {
        self.call(|s| s.table.statuses.clone()).unwrap_or_default()
    }

    /// Unregister everything and stop the thread.
    pub fn shutdown(&self) {
        self.inner.stop();
        if unsafe { GetCurrentThreadId() } != self.inner.thread_id {
            if let Some(join) = self.inner.join.lock().take() {
                let _ = join.join();
            }
        }
    }
}

fn current_modifiers() -> u32 {
    let down = |vk: i32| unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 };
    let mut mods = 0u32;
    if down(0x11) {
        mods |= MOD_CTRL;
    }
    if down(0x12) {
        mods |= MOD_ALT;
    }
    if down(0x10) {
        mods |= MOD_SHIFT;
    }
    if down(0x5B) || down(0x5C) {
        mods |= MOD_WIN;
    }
    mods
}

unsafe extern "system" fn mouse_hook_proc(n_code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if n_code >= 0 {
        let msg = wparam.0 as u32;
        if msg == WM_XBUTTONDOWN || msg == WM_XBUTTONUP {
            let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            let xbutton = (info.mouseData >> 16) & 0xFFFF;
            let vk = match xbutton {
                1 => Some(VK_XBUTTON1),
                2 => Some(VK_XBUTTON2),
                _ => None,
            };
            if let Some(vk) = vk {
                let bit = 1u32 << xbutton;
                let swallow = STATE.with(|cell| {
                    let Ok(mut guard) = cell.try_borrow_mut() else {
                        return false;
                    };
                    let Some(state) = guard.as_mut() else {
                        return false;
                    };
                    if msg == WM_XBUTTONDOWN {
                        let target = Combo { modifiers: current_modifiers(), vk };
                        if let Some((&id, _)) = state.registrar.mouse_bindings.iter().find(|(_, c)| **c == target) {
                            state.registrar.swallowed_xbuttons |= bit;
                            let _ = PostMessageW(
                                Some(state.registrar.hwnd),
                                WM_MOUSE_HOTKEY,
                                WPARAM(id as usize),
                                LPARAM(0),
                            );
                            return true;
                        }
                        false
                    } else if (state.registrar.swallowed_xbuttons & bit) != 0 {
                        state.registrar.swallowed_xbuttons &= !bit;
                        true
                    } else {
                        false
                    }
                });
                if swallow {
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, n_code, wparam, lparam)
}

unsafe extern "system" fn hotkey_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn create_message_window() -> anyhow::Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(hotkey_wndproc),
            hInstance: instance.into(),
            lpszClassName: w!("SnipaHotkeys"),
            ..Default::default()
        };
        // Fails harmlessly with "class already exists" when a second manager starts.
        RegisterClassExW(&class);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("SnipaHotkeys"),
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )?;
        Ok(hwnd)
    }
}

fn hotkey_thread(sink: HotkeySink, jobs: Receiver<Job>, ready: Sender<anyhow::Result<(u32, isize)>>) {
    let hwnd = match create_message_window() {
        Ok(hwnd) => hwnd,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(ThreadState { table: Table::default(), registrar: Win32Registrar::new(hwnd), sink });
    });
    let _ = ready.send(Ok((unsafe { GetCurrentThreadId() }, hwnd.0 as isize)));

    let mut msg = MSG::default();
    // Messages are handled here rather than in the window procedure: everything this thread
    // cares about is posted, and it keeps the state borrow out of re-entrant window calls.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        match msg.message {
            WM_HOTKEY | WM_MOUSE_HOTKEY => {
                let fired = STATE.with(|cell| {
                    let guard = cell.borrow();
                    let state = guard.as_ref()?;
                    let action = action_of_id(msg.wParam.0 as i32)?;
                    let held = action == HotkeyAction::QuickContextFocus && state.table.quick_context.is_some()
                        || state.table.registered.contains_key(&action);
                    held.then(|| (state.sink.clone(), action))
                });
                // The borrow is released before the sink runs, so the sink may call back in.
                if let Some((sink, action)) = fired {
                    sink(action);
                }
            }
            WM_RUN_JOBS => {
                while let Ok(job) = jobs.try_recv() {
                    STATE.with(|cell| {
                        if let Some(state) = cell.borrow_mut().as_mut() {
                            job(state);
                        }
                    });
                }
            }
            WM_STOP => unsafe { PostQuitMessage(0) },
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }

    STATE.with(|cell| {
        if let Some(mut state) = cell.borrow_mut().take() {
            state.table.clear(&mut state.registrar);
        }
    });
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pretends some combos belong to other applications.
    #[derive(Default)]
    struct FakeOs {
        foreign: HashSet<Combo>,
        ours: HashMap<i32, Combo>,
        log: Vec<String>,
    }

    impl FakeOs {
        fn with_foreign(combos: &[&str]) -> Self {
            Self { foreign: combos.iter().map(|c| parse_combo(c).unwrap()).collect(), ..Default::default() }
        }
    }

    impl Registrar for FakeOs {
        fn register(&mut self, id: i32, combo: Combo) -> bool {
            if self.foreign.contains(&combo) || self.ours.values().any(|c| *c == combo) || self.ours.contains_key(&id)
            {
                return false;
            }
            self.ours.insert(id, combo);
            if id != PROBE_ID {
                self.log.push(format!("+{}", format_combo(&combo)));
            }
            true
        }

        fn unregister(&mut self, id: i32) {
            if let Some(combo) = self.ours.remove(&id) {
                if id != PROBE_ID {
                    self.log.push(format!("-{}", format_combo(&combo)));
                }
            }
        }
    }

    fn empty_map() -> HotkeyMap {
        let mut map = HotkeyMap::default();
        for (action, _) in actions_of(&HotkeyMap::default()) {
            set_action(&mut map, action, "");
        }
        map
    }

    fn status(statuses: &[HotkeyStatus], action: HotkeyAction) -> &HotkeyStatus {
        statuses.iter().find(|s| s.action == action).unwrap()
    }

    #[test]
    fn parses_modifiers_in_any_order_and_case() {
        let expected = Combo { modifiers: MOD_CTRL | MOD_ALT, vk: u32::from(b'N') };
        for text in ["Ctrl+Alt+N", "alt+ctrl+n", " CTRL + ALT + N ", "Control+Alt+n", "n+ctrl+alt"] {
            assert_eq!(parse_combo(text), Ok(expected), "{text}");
        }
        assert_eq!(
            parse_combo("Win+Shift+F2"),
            Ok(Combo { modifiers: MOD_WIN | MOD_SHIFT, vk: 0x71 })
        );
        assert_eq!(parse_combo("Ctrl+Alt+Shift+1").unwrap().vk, 0x31);
        assert_eq!(parse_combo("ctrl+f24").unwrap().vk, 0x87);
    }

    #[test]
    fn parses_named_keys_and_aliases() {
        let vk = |text: &str| parse_combo(text).unwrap().vk;
        assert_eq!(vk("Ctrl+Alt+Space"), 0x20);
        assert_eq!(vk("Ctrl+Alt+Esc"), 0x1B);
        assert_eq!(vk("Ctrl+Alt+Escape"), 0x1B);
        assert_eq!(vk("Ctrl+Enter"), 0x0D);
        assert_eq!(vk("Ctrl+Tab"), 0x09);
        assert_eq!(vk("PrintScreen"), 0x2C);
        assert_eq!(vk("prtsc"), 0x2C);
        assert_eq!(vk("Alt+PrtSc"), 0x2C);
        assert_eq!(vk("Ctrl+Up"), 0x26);
        assert_eq!(vk("Ctrl+Down"), 0x28);
        assert_eq!(vk("Ctrl+Left"), 0x25);
        assert_eq!(vk("Ctrl+Right"), 0x27);
        assert_eq!(vk("Ctrl+Home"), 0x24);
        assert_eq!(vk("Ctrl+End"), 0x23);
        assert_eq!(vk("Ctrl+PageUp"), 0x21);
        assert_eq!(vk("Ctrl+PageDown"), 0x22);
        assert_eq!(vk("Ctrl+Insert"), 0x2D);
        assert_eq!(vk("Ctrl+Delete"), 0x2E);
        assert_eq!(vk("Ctrl+;"), 0xBA);
        assert_eq!(vk("Ctrl+/"), 0xBF);
        assert_eq!(vk("Ctrl+["), 0xDB);
        assert_eq!(vk("Ctrl++"), 0xBB);
        assert_eq!(vk("Ctrl+="), 0xBB);
        assert_eq!(vk("Ctrl+Num5"), 0x65);
    }

    #[test]
    fn rejects_bad_combos() {
        assert_eq!(parse_combo(""), Err(ComboError::Empty));
        assert_eq!(parse_combo("   "), Err(ComboError::Empty));
        assert_eq!(parse_combo("Ctrl+Alt"), Err(ComboError::Empty));
        assert_eq!(parse_combo("Ctrl+"), Err(ComboError::Empty));
        assert_eq!(parse_combo("Esc"), Err(ComboError::NoModifier));
        assert_eq!(parse_combo("escape"), Err(ComboError::NoModifier));
        assert_eq!(parse_combo("A"), Err(ComboError::NoModifier));
        assert_eq!(parse_combo("F5"), Err(ComboError::NoModifier));
        assert_eq!(parse_combo("Space"), Err(ComboError::NoModifier));
        assert_eq!(parse_combo("Ctrl+Bogus"), Err(ComboError::UnknownKey("Bogus".into())));
        assert_eq!(parse_combo("Ctrl+F25"), Err(ComboError::UnknownKey("F25".into())));
        assert_eq!(parse_combo("Ctrl+F0"), Err(ComboError::UnknownKey("F0".into())));
        assert_eq!(parse_combo("Ctrl+A+B"), Err(ComboError::UnknownKey("B".into())));
        // PrintScreen is the one key allowed without a modifier.
        assert!(parse_combo("PrintScreen").is_ok());
    }

    #[test]
    fn format_is_canonical_and_round_trips() {
        assert_eq!(format_combo(&parse_combo("shift+win+alt+ctrl+k").unwrap()), "Ctrl+Alt+Shift+Win+K");
        assert_eq!(format_combo(&parse_combo("alt+escape").unwrap()), "Alt+Esc");
        assert_eq!(format_combo(&parse_combo("prtsc").unwrap()), "PrintScreen");
        assert_eq!(format_combo(&parse_combo("ctrl++").unwrap()), "Ctrl+=");
        assert_eq!(format_combo(&Combo { modifiers: MOD_CTRL, vk: 0xE2 }), "Ctrl+VK_0xE2");

        let mut samples: Vec<String> = actions_of(&HotkeyMap::default()).into_iter().map(|(_, c)| c).collect();
        for (action, _) in actions_of(&HotkeyMap::default()) {
            samples.extend(candidates(action));
        }
        samples.extend(["Ctrl+VK_0xE2", "Ctrl+Num0", "Alt+F24", "Ctrl+\\", "Ctrl+'"].map(String::from));
        for text in samples {
            let combo = parse_combo(&text).unwrap_or_else(|e| panic!("{text}: {e}"));
            let canonical = format_combo(&combo);
            assert_eq!(canonical, text, "defaults and candidates are stored in canonical form");
            assert_eq!(parse_combo(&canonical), Ok(combo));
        }
    }

    #[test]
    fn actions_and_set_action_round_trip() {
        let defaults = HotkeyMap::default();
        let actions = actions_of(&defaults);
        assert_eq!(actions.len(), 6 + 2 * MAX_WINDOWS);
        assert_eq!(actions[0], (HotkeyAction::ClassicSnip, "Ctrl+Shift+S".into()));
        assert_eq!(actions[3], (HotkeyAction::CaptureWindow(1), "Ctrl+Alt+1".into()));
        assert_eq!(actions[8], (HotkeyAction::RecordWindow(1), "Ctrl+Alt+Shift+1".into()));
        assert_eq!(actions.last().unwrap(), &(HotkeyAction::CloseWindow, "Ctrl+Alt+Esc".into()));

        let mut rebuilt = empty_map();
        for (action, combo) in &actions {
            set_action(&mut rebuilt, *action, combo);
        }
        assert_eq!(rebuilt, defaults);

        let mut map = defaults.clone();
        for (i, (action, _)) in actions.iter().enumerate() {
            set_action(&mut map, *action, &format!("Ctrl+Alt+F{}", i + 1));
        }
        for (i, (action, combo)) in actions_of(&map).iter().enumerate() {
            assert_eq!(*action, actions[i].0);
            assert_eq!(combo, &format!("Ctrl+Alt+F{}", i + 1));
        }

        // Out-of-range slots are ignored; short lists are padded.
        let mut short = HotkeyMap { capture_window: vec![], ..HotkeyMap::default() };
        set_action(&mut short, HotkeyAction::CaptureWindow(9), "Ctrl+9");
        set_action(&mut short, HotkeyAction::CaptureWindow(0), "Ctrl+0");
        assert!(short.capture_window.is_empty());
        set_action(&mut short, HotkeyAction::CaptureWindow(3), "Ctrl+3");
        assert_eq!(short.capture_window, vec!["", "", "Ctrl+3", "", ""]);
    }

    #[test]
    fn action_ids_are_unique_and_reversible() {
        let mut seen = HashSet::new();
        for (action, _) in actions_of(&HotkeyMap::default()) {
            let id = action_id(action);
            assert!(seen.insert(id));
            assert_eq!(action_of_id(id), Some(action));
            assert_ne!(id, PROBE_ID);
        }
    }

    #[test]
    fn apply_registers_defaults_and_marks_on_demand() {
        let mut os = FakeOs::default();
        let mut table = Table::default();
        let statuses = table.apply(&mut os, &HotkeyMap::default());
        for s in &statuses {
            let expected = if s.action == HotkeyAction::QuickContextFocus {
                HotkeyState::OnDemand
            } else {
                HotkeyState::Registered
            };
            assert_eq!(s.state, expected, "{:?}", s.action);
            assert_eq!(s.suggestion, None);
        }
        assert_eq!(os.ours.len(), statuses.len() - 1);
        assert_eq!(table.statuses, statuses);
    }

    #[test]
    fn apply_reports_states() {
        let mut os = FakeOs::with_foreign(&["Ctrl+Alt+N"]);
        let mut table = Table::default();
        let mut map = empty_map();
        map.new_window = "Ctrl+Alt+N".into();
        map.capture_all = "Esc".into();
        map.toggle_panel = "Ctrl+Nope".into();
        map.close_window = "ctrl+alt+esc".into();
        let statuses = table.apply(&mut os, &map);

        let new_window = status(&statuses, HotkeyAction::NewWindow);
        assert_eq!(new_window.state, HotkeyState::Conflict);
        assert_eq!(new_window.suggestion.as_deref(), Some("Ctrl+Alt+Shift+N"));
        assert_eq!(status(&statuses, HotkeyAction::CaptureAll).state, HotkeyState::Invalid);
        assert_eq!(status(&statuses, HotkeyAction::TogglePanel).state, HotkeyState::Invalid);
        assert_eq!(status(&statuses, HotkeyAction::ClassicSnip).state, HotkeyState::Unbound);
        let close = status(&statuses, HotkeyAction::CloseWindow);
        assert_eq!(close.state, HotkeyState::Registered);
        assert_eq!(close.combo, "ctrl+alt+esc", "the status echoes the map text");
    }

    #[test]
    fn duplicate_in_one_map_first_wins() {
        let mut os = FakeOs::default();
        let mut table = Table::default();
        let mut map = empty_map();
        map.new_window = "Ctrl+Alt+N".into();
        map.capture_all = "alt+ctrl+n".into();
        let statuses = table.apply(&mut os, &map);
        assert_eq!(status(&statuses, HotkeyAction::NewWindow).state, HotkeyState::Registered);
        let dup = status(&statuses, HotkeyAction::CaptureAll);
        assert_eq!(dup.state, HotkeyState::Conflict);
        assert_eq!(dup.suggestion.as_deref(), Some("Ctrl+Alt+Space"));
    }

    #[test]
    fn suggestions_skip_taken_and_already_suggested_combos() {
        let mut os = FakeOs::with_foreign(&["Ctrl+Alt+1", "Ctrl+Alt+2"]);
        let mut table = Table::default();
        let mut map = empty_map();
        set_action(&mut map, HotkeyAction::CaptureWindow(1), "Ctrl+Alt+1");
        set_action(&mut map, HotkeyAction::CaptureWindow(2), "Ctrl+Alt+2");
        // Window 3 already uses Window 1's first alternative.
        set_action(&mut map, HotkeyAction::CaptureWindow(3), "Alt+Shift+1");
        let statuses = table.apply(&mut os, &map);
        assert_eq!(status(&statuses, HotkeyAction::CaptureWindow(1)).suggestion.as_deref(), Some("Ctrl+Alt+F1"));
        assert_eq!(status(&statuses, HotkeyAction::CaptureWindow(2)).suggestion.as_deref(), Some("Alt+Shift+2"));
        assert_eq!(status(&statuses, HotkeyAction::CaptureWindow(3)).state, HotkeyState::Registered);
    }

    #[test]
    fn apply_diffs_against_current_registrations() {
        let mut os = FakeOs::default();
        let mut table = Table::default();
        let mut map = empty_map();
        map.new_window = "Ctrl+Alt+N".into();
        map.capture_all = "Ctrl+Alt+Space".into();
        table.apply(&mut os, &map);
        os.log.clear();

        // Unchanged bindings are left alone.
        table.apply(&mut os, &map);
        assert!(os.log.is_empty(), "{:?}", os.log);

        // Swapping two combos works in one apply.
        map.new_window = "Ctrl+Alt+Space".into();
        map.capture_all = "Ctrl+Alt+N".into();
        let statuses = table.apply(&mut os, &map);
        assert!(statuses.iter().all(|s| s.state != HotkeyState::Conflict));
        assert_eq!(table.registered[&HotkeyAction::NewWindow], parse_combo("Ctrl+Alt+Space").unwrap());
        assert_eq!(table.registered[&HotkeyAction::CaptureAll], parse_combo("Ctrl+Alt+N").unwrap());

        // Unbinding releases the registration.
        os.log.clear();
        map.capture_all.clear();
        table.apply(&mut os, &map);
        assert_eq!(os.log, vec!["-Ctrl+Alt+N"]);
    }

    #[test]
    fn probe_states() {
        let mut os = FakeOs::with_foreign(&["Ctrl+Alt+N"]);
        let mut table = Table::default();
        let mut map = empty_map();
        map.toggle_panel = "Ctrl+Alt+H".into();
        table.apply(&mut os, &map);
        assert_eq!(table.probe(&mut os, "Ctrl+Alt+H"), HotkeyState::Registered);
        assert_eq!(table.probe(&mut os, "Ctrl+Alt+N"), HotkeyState::Conflict);
        assert_eq!(table.probe(&mut os, "Ctrl+Alt+J"), HotkeyState::Unbound);
        assert_eq!(table.probe(&mut os, "Esc"), HotkeyState::Invalid);
        assert_eq!(table.probe(&mut os, ""), HotkeyState::Unbound);
        assert!(!os.ours.contains_key(&PROBE_ID), "probes never stay registered");
    }

    #[test]
    fn first_run_prefers_print_screen_then_default() {
        let mut os = FakeOs::default();
        let mut table = Table::default();
        let mut map = HotkeyMap::default();
        let statuses = table.resolve_first_run(&mut os, &mut map);
        assert_eq!(map.classic_snip, "PrintScreen");
        assert_eq!(HotkeyMap { classic_snip: "Ctrl+Shift+S".into(), ..map.clone() }, HotkeyMap::default());
        assert!(statuses.iter().all(|s| matches!(s.state, HotkeyState::Registered | HotkeyState::OnDemand)));

        // PrintScreen held by Windows: classic snip keeps Ctrl+Shift+S.
        let mut os = FakeOs::with_foreign(&["PrintScreen"]);
        let mut table = Table::default();
        let mut map = HotkeyMap::default();
        table.resolve_first_run(&mut os, &mut map);
        assert_eq!(map, HotkeyMap::default());

        // Both taken: the next free alternative.
        let mut os = FakeOs::with_foreign(&["PrintScreen", "Ctrl+Shift+S"]);
        let mut table = Table::default();
        let mut map = HotkeyMap::default();
        let statuses = table.resolve_first_run(&mut os, &mut map);
        assert_eq!(map.classic_snip, "Ctrl+Alt+S");
        assert_eq!(status(&statuses, HotkeyAction::ClassicSnip).state, HotkeyState::Registered);
    }

    #[test]
    fn first_run_replaces_conflicts_with_free_alternatives() {
        let mut os = FakeOs::with_foreign(&["PrintScreen", "Ctrl+Alt+N", "Ctrl+Alt+2", "Alt+Shift+2", "Ctrl+K"]);
        let mut table = Table::default();
        let mut map = HotkeyMap::default();
        let statuses = table.resolve_first_run(&mut os, &mut map);
        assert_eq!(map.new_window, "Ctrl+Alt+Shift+N");
        assert_eq!(map.capture_window[1], "Ctrl+Alt+F2");
        assert_eq!(map.capture_window[0], "Ctrl+Alt+1");
        assert_eq!(map.quick_context_focus, "Ctrl+Alt+K");
        assert_eq!(map.close_window, "Ctrl+Alt+Esc");
        assert!(statuses.iter().all(|s| matches!(s.state, HotkeyState::Registered | HotkeyState::OnDemand)));

        // A user-chosen classic binding is respected when free; unbound stays unbound.
        let mut os = FakeOs::default();
        let mut table = Table::default();
        let mut map = HotkeyMap { classic_snip: "Ctrl+Alt+F9".into(), toggle_panel: String::new(), ..Default::default() };
        let statuses = table.resolve_first_run(&mut os, &mut map);
        assert_eq!(map.classic_snip, "Ctrl+Alt+F9");
        assert_eq!(map.toggle_panel, "");
        assert_eq!(status(&statuses, HotkeyAction::TogglePanel).state, HotkeyState::Unbound);
    }

    #[test]
    fn first_run_leaves_a_binding_with_no_free_alternative_as_conflict() {
        let taken = candidates(HotkeyAction::TogglePanel);
        let refs: Vec<&str> = taken.iter().map(String::as_str).collect();
        let mut os = FakeOs::with_foreign(&refs);
        let mut table = Table::default();
        let mut map = HotkeyMap::default();
        let statuses = table.resolve_first_run(&mut os, &mut map);
        let toggle = status(&statuses, HotkeyAction::TogglePanel);
        assert_eq!(map.toggle_panel, "Ctrl+Alt+H");
        assert_eq!(toggle.state, HotkeyState::Conflict);
        assert_eq!(toggle.suggestion, None);
    }

    #[test]
    fn quick_context_registers_on_demand() {
        let mut os = FakeOs::with_foreign(&["Ctrl+J"]);
        let mut table = Table::default();
        assert_eq!(table.set_quick_context_active(&mut os, "Ctrl+K", true), HotkeyState::Registered);
        assert_eq!(table.set_quick_context_active(&mut os, "Ctrl+K", true), HotkeyState::Registered);
        assert_eq!(table.probe(&mut os, "ctrl+k"), HotkeyState::Registered);
        assert_eq!(table.set_quick_context_active(&mut os, "Ctrl+K", false), HotkeyState::OnDemand);
        assert!(os.ours.is_empty());
        assert_eq!(table.set_quick_context_active(&mut os, "Ctrl+J", true), HotkeyState::Conflict);
        assert_eq!(table.set_quick_context_active(&mut os, "K", true), HotkeyState::Invalid);
        assert_eq!(table.set_quick_context_active(&mut os, "", true), HotkeyState::Unbound);

        table.set_quick_context_active(&mut os, "Ctrl+K", true);
        let mut map = empty_map();
        map.new_window = "Ctrl+K".into();
        let statuses = table.apply(&mut os, &map);
        assert_eq!(status(&statuses, HotkeyAction::NewWindow).state, HotkeyState::Conflict);
        table.clear(&mut os);
        assert!(os.ours.is_empty());
    }

    #[test]
    fn mouse_side_buttons_parse_format_and_bind_independently() {
        let m4 = parse_combo("Mouse4").unwrap();
        let m5 = parse_combo("Mouse5").unwrap();
        assert_ne!(m4, m5);
        assert_eq!(m4, Combo { modifiers: 0, vk: VK_XBUTTON1 });
        assert_eq!(m5, Combo { modifiers: 0, vk: VK_XBUTTON2 });
        assert_eq!(format_combo(&m4), "Mouse4");
        assert_eq!(format_combo(&m5), "Mouse5");
        assert_eq!(parse_combo("xbutton1"), Ok(m4));
        assert_eq!(parse_combo("MB5"), Ok(m5));
        assert_eq!(
            format_combo(&parse_combo("shift+ctrl+mouse4").unwrap()),
            "Ctrl+Shift+Mouse4"
        );

        let mut os = FakeOs::default();
        let mut table = Table::default();
        let mut map = empty_map();
        map.classic_snip = "Mouse4".into();
        map.capture_all = "Mouse5".into();
        map.new_window = "Ctrl+Mouse4".into();
        let statuses = table.apply(&mut os, &map);
        assert_eq!(status(&statuses, HotkeyAction::ClassicSnip).state, HotkeyState::Registered);
        assert_eq!(status(&statuses, HotkeyAction::CaptureAll).state, HotkeyState::Registered);
        assert_eq!(status(&statuses, HotkeyAction::NewWindow).state, HotkeyState::Registered);
        assert_eq!(table.probe(&mut os, "Mouse4"), HotkeyState::Registered);
        assert_eq!(table.probe(&mut os, "Mouse5"), HotkeyState::Registered);
        assert_eq!(table.probe(&mut os, "Alt+Mouse5"), HotkeyState::Unbound);
    }
}
