//! Conflict-free global hotkeys via `RegisterHotKey` (PRD §10.2). Owner: WS-2.
//!
//! A dedicated thread owns the registrations and the `WM_HOTKEY` loop. Bare `Esc` (or any
//! combo without a modifier, other than `PrintScreen`) is rejected as `Invalid`: Snipa never
//! intercepts unmodified keys globally (PRD §5.6).

use std::sync::Arc;

use crate::ipc::{HotkeyAction, HotkeyMap, HotkeyState, HotkeyStatus};

pub type HotkeySink = Arc<dyn Fn(HotkeyAction) + Send + Sync>;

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

/// Parse `Ctrl+Alt+N`, `Ctrl+Shift+S`, `Ctrl+Alt+Esc`, `Ctrl+Alt+Space`, `PrintScreen`,
/// `Ctrl+Alt+Shift+1`, `Win+Shift+F2` ... Case-insensitive, order-insensitive modifiers.
pub fn parse_combo(_combo: &str) -> Result<Combo, ComboError> {
    todo!("WS-2")
}

/// Canonical text form: modifiers in `Ctrl+Alt+Shift+Win` order, then the key.
pub fn format_combo(_combo: &Combo) -> String {
    todo!("WS-2")
}

/// Every action in a map with its combo string, in display order.
pub fn actions_of(_map: &HotkeyMap) -> Vec<(HotkeyAction, String)> {
    todo!("WS-2")
}

/// Write `combo` into the map slot for `action`.
pub fn set_action(_map: &mut HotkeyMap, _action: HotkeyAction, _combo: &str) {
    todo!("WS-2")
}

/// Handle to the hotkey thread. Cheap to clone.
#[derive(Clone)]
pub struct HotkeyManager {
    _inner: Arc<()>,
}

impl HotkeyManager {
    pub fn start(_sink: HotkeySink) -> anyhow::Result<Self> {
        todo!("WS-2")
    }

    /// Is `combo` free right now? Registers and immediately unregisters a throwaway id.
    /// A combo Snipa itself currently holds reports `Registered`.
    pub fn probe(&self, _combo: &str) -> HotkeyState {
        todo!("WS-2")
    }

    /// Replace all registrations with `map`. `quick_context_focus` is validated but not
    /// registered (state `OnDemand`). Conflicts carry a free `suggestion` when one exists.
    pub fn apply(&self, _map: &HotkeyMap) -> Vec<HotkeyStatus> {
        todo!("WS-2")
    }

    /// First-run scan: for every conflicting binding pick the first free candidate (e.g.
    /// `PrintScreen` then `Ctrl+Shift+S` for classic snip), write it into `map`, then `apply`.
    pub fn resolve_first_run(&self, _map: &mut HotkeyMap) -> Vec<HotkeyStatus> {
        todo!("WS-2")
    }

    /// Register / unregister the Quick-Context focus hotkey (active only during the countdown).
    pub fn set_quick_context_active(&self, _combo: &str, _active: bool) -> HotkeyState {
        todo!("WS-2")
    }

    /// Last result of `apply`.
    pub fn statuses(&self) -> Vec<HotkeyStatus> {
        todo!("WS-2")
    }

    /// Unregister everything and stop the thread.
    pub fn shutdown(&self) {
        todo!("WS-2")
    }
}
