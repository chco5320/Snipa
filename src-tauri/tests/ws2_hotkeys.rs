//! Desktop tests for the global hotkey manager: real `RegisterHotKey` registrations and real
//! synthetic key presses. Every test holds the cross-process desktop lock.

mod common;

use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use snipa_lib::ipc::{HotkeyAction, HotkeyMap, HotkeyState, HotkeyStatus};
use snipa_lib::win32::hotkeys::{actions_of, parse_combo, set_action, HotkeyManager};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_SHIFT,
};

// F13..F24 with Shift: no physical key on this machine, no application shortcut, and a lone
// Shift tap has no side effect in whatever application has the keyboard.
const FIRE_COMBO: &str = "Shift+F22";
const FOREIGN_COMBO: &str = "Shift+F21";
const QUICK_COMBO: &str = "Shift+F20";
const FREE_COMBO: &str = "Shift+F19";

/// Shuts the manager down even when an assertion fails, so no hotkey outlives the test.
struct Manager(HotkeyManager);

impl Drop for Manager {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

fn start() -> (Manager, Receiver<HotkeyAction>) {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let manager = HotkeyManager::start(Arc::new(move |action| {
        let _ = tx.lock().unwrap().send(action);
    }))
    .expect("start hotkey manager");
    (Manager(manager), rx)
}

/// A map with every action unbound, so tests only register the combos they name.
fn empty_map() -> HotkeyMap {
    let mut map = HotkeyMap::default();
    for (action, _) in actions_of(&HotkeyMap::default()) {
        set_action(&mut map, action, "");
    }
    map
}

fn status(statuses: &[HotkeyStatus], action: HotkeyAction) -> &HotkeyStatus {
    statuses.iter().find(|s| s.action == action).expect("status for action")
}

fn key(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// Wait until no modifier key is physically or synthetically held. Another program (or the
/// person at the keyboard) holding Ctrl / Alt / Win would turn `Shift+F22` into another combo.
fn wait_for_idle_modifiers() {
    let held = || [0x10, 0x11, 0x12, 0x5B, 0x5C].iter().any(|vk| unsafe { GetAsyncKeyState(*vk) } as u16 & 0x8000 != 0);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while held() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Press and release `Shift+<vk>`, always releasing both keys.
fn press_shift_plus(vk: u32) {
    wait_for_idle_modifiers();
    let vk = VIRTUAL_KEY(vk as u16);
    let down = KEYBD_EVENT_FLAGS(0);
    let inputs = [key(VK_SHIFT, down), key(vk, down), key(vk, KEYEVENTF_KEYUP), key(VK_SHIFT, KEYEVENTF_KEYUP)];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    assert_eq!(sent, inputs.len() as u32, "SendInput was blocked");
}

/// Press the combo and wait for the sink. The keyboard is shared with everything else on this
/// desktop, so a press that was disturbed is repeated (and reported) before giving up.
fn press_until_fired(combo: &str, fired: &Receiver<HotkeyAction>) -> Option<HotkeyAction> {
    for attempt in 1..=3 {
        press_shift_plus(parse_combo(combo).unwrap().vk);
        if let Ok(action) = fired.recv_timeout(Duration::from_millis(1500)) {
            if attempt > 1 {
                println!("note: {combo} fired on attempt {attempt}; an earlier press was disturbed");
            }
            return Some(action);
        }
    }
    None
}

/// Hold a combo the way another application would: registered to this (test) thread.
struct ForeignHotkey(i32);

impl ForeignHotkey {
    fn try_register(id: i32, combo: &str) -> Option<Self> {
        let combo = parse_combo(combo).unwrap();
        unsafe { RegisterHotKey(None, id, HOT_KEY_MODIFIERS(combo.modifiers), combo.vk).ok()? };
        Some(Self(id))
    }
}

impl Drop for ForeignHotkey {
    fn drop(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(None, self.0);
        }
    }
}

#[test]
fn registered_combo_fires_the_sink_and_is_released_on_shutdown() {
    let _desktop = common::desktop_lock();
    let (manager, fired) = start();
    let mut map = empty_map();
    map.new_window = FIRE_COMBO.into();

    let statuses = manager.0.apply(&map);
    assert_eq!(status(&statuses, HotkeyAction::NewWindow).state, HotkeyState::Registered, "{statuses:?}");
    assert_eq!(status(&statuses, HotkeyAction::ClassicSnip).state, HotkeyState::Unbound);
    assert_eq!(manager.0.statuses(), statuses);
    assert_eq!(manager.0.probe(FIRE_COMBO), HotkeyState::Registered, "a combo Snipa holds probes as Registered");
    assert!(ForeignHotkey::try_register(0x51, FIRE_COMBO).is_none(), "the OS really holds the combo for Snipa");

    assert_eq!(press_until_fired(FIRE_COMBO, &fired), Some(HotkeyAction::NewWindow));
    assert!(fired.recv_timeout(Duration::from_millis(200)).is_err(), "one press, one event");

    // Rebinding moves the registration: the old combo goes quiet and becomes free.
    map.new_window = FREE_COMBO.into();
    map.toggle_panel = FIRE_COMBO.into();
    let statuses = manager.0.apply(&map);
    assert_eq!(status(&statuses, HotkeyAction::NewWindow).state, HotkeyState::Registered);
    assert_eq!(status(&statuses, HotkeyAction::TogglePanel).state, HotkeyState::Registered);
    assert_eq!(press_until_fired(FIRE_COMBO, &fired), Some(HotkeyAction::TogglePanel));

    manager.0.shutdown();
    for (id, combo) in [(0x52, FIRE_COMBO), (0x53, FREE_COMBO)] {
        assert!(ForeignHotkey::try_register(id, combo).is_some(), "{combo} is unregistered after shutdown");
    }
    assert!(manager.0.statuses().is_empty(), "calls after shutdown return instead of hanging");
}

#[test]
fn combo_held_by_another_window_is_a_conflict_with_a_free_suggestion() {
    let _desktop = common::desktop_lock();
    let foreign = ForeignHotkey::try_register(0x61, FOREIGN_COMBO).expect("test combo should be free on this machine");
    let (manager, _fired) = start();

    assert_eq!(manager.0.probe(FOREIGN_COMBO), HotkeyState::Conflict);
    assert_eq!(manager.0.probe(FREE_COMBO), HotkeyState::Unbound, "a free combo probes as free (Unbound)");
    assert!(ForeignHotkey::try_register(0x62, FREE_COMBO).is_some(), "probing leaves nothing registered");

    let mut map = empty_map();
    map.capture_all = FOREIGN_COMBO.into();
    map.toggle_panel = FOREIGN_COMBO.to_lowercase();
    let statuses = manager.0.apply(&map);

    let capture_all = status(&statuses, HotkeyAction::CaptureAll);
    assert_eq!(capture_all.state, HotkeyState::Conflict);
    let suggestion = capture_all.suggestion.clone().expect("a free alternative is suggested");
    let suggested = parse_combo(&suggestion).expect("the suggestion parses");
    assert_ne!(suggested, parse_combo(FOREIGN_COMBO).unwrap());
    assert_eq!(manager.0.probe(&suggestion), HotkeyState::Unbound, "the suggestion really is free");

    // Same combo again in the same map: also a conflict, with a different suggestion.
    let toggle = status(&statuses, HotkeyAction::TogglePanel);
    assert_eq!(toggle.state, HotkeyState::Conflict);
    assert!(toggle.suggestion.is_some());
    assert_ne!(toggle.suggestion, capture_all.suggestion);

    // Once the other owner lets go, the same map applies cleanly.
    drop(foreign);
    let statuses = manager.0.apply(&map);
    assert_eq!(status(&statuses, HotkeyAction::CaptureAll).state, HotkeyState::Registered);
    assert_eq!(status(&statuses, HotkeyAction::TogglePanel).state, HotkeyState::Conflict, "first action wins");
}

#[test]
fn bare_keys_are_invalid_and_never_registered() {
    let _desktop = common::desktop_lock();
    let (manager, fired) = start();
    let mut map = empty_map();
    map.close_window = "Esc".into();
    map.capture_all = "Space".into();
    map.new_window = "Ctrl+Nonsense".into();
    let statuses = manager.0.apply(&map);
    for action in [HotkeyAction::CloseWindow, HotkeyAction::CaptureAll, HotkeyAction::NewWindow] {
        let s = status(&statuses, action);
        assert_eq!(s.state, HotkeyState::Invalid, "{action:?}");
        assert_eq!(s.suggestion, None);
    }
    assert_eq!(manager.0.probe("Esc"), HotkeyState::Invalid);
    assert_eq!(manager.0.probe("escape"), HotkeyState::Invalid);
    assert_eq!(manager.0.probe(""), HotkeyState::Unbound);
    assert_eq!(manager.0.set_quick_context_active("Esc", true), HotkeyState::Invalid);
    // Nothing was registered, so bare Esc is still free for the test to grab without modifiers.
    let esc = unsafe { RegisterHotKey(None, 0x71, HOT_KEY_MODIFIERS(0), 0x1B) };
    if esc.is_ok() {
        unsafe {
            let _ = UnregisterHotKey(None, 0x71);
        }
    }
    assert!(esc.is_ok(), "Snipa must not hold bare Esc");
    assert!(fired.try_recv().is_err());
}

#[test]
fn quick_context_combo_is_registered_only_on_demand() {
    let _desktop = common::desktop_lock();
    let (manager, fired) = start();
    let mut map = empty_map();
    map.quick_context_focus = QUICK_COMBO.into();
    let statuses = manager.0.apply(&map);
    assert_eq!(status(&statuses, HotkeyAction::QuickContextFocus).state, HotkeyState::OnDemand);
    {
        let held = ForeignHotkey::try_register(0x81, QUICK_COMBO);
        assert!(held.is_some(), "apply does not register the quick-context combo");
    }

    assert_eq!(manager.0.set_quick_context_active(QUICK_COMBO, true), HotkeyState::Registered);
    assert_eq!(press_until_fired(QUICK_COMBO, &fired), Some(HotkeyAction::QuickContextFocus));

    assert_eq!(manager.0.set_quick_context_active(QUICK_COMBO, false), HotkeyState::OnDemand);
    assert!(ForeignHotkey::try_register(0x82, QUICK_COMBO).is_some(), "released when the countdown ends");
}

#[test]
fn sink_may_call_back_into_the_manager() {
    let _desktop = common::desktop_lock();
    let (tx, rx) = channel::<(HotkeyAction, usize, HotkeyState)>();
    let tx = Mutex::new(tx);
    let slot: Arc<Mutex<Option<HotkeyManager>>> = Arc::new(Mutex::new(None));
    let inside = slot.clone();
    let manager = Manager(
        HotkeyManager::start(Arc::new(move |action| {
            // Runs on the hotkey thread: these calls must complete inline, not deadlock.
            let manager = inside.lock().unwrap().clone();
            if let Some(manager) = manager {
                let count = manager.statuses().len();
                let probe = manager.probe(FIRE_COMBO);
                let _ = tx.lock().unwrap().send((action, count, probe));
            }
        }))
        .unwrap(),
    );
    *slot.lock().unwrap() = Some(manager.0.clone());

    let mut map = empty_map();
    map.capture_all = FIRE_COMBO.into();
    let statuses = manager.0.apply(&map);
    assert_eq!(status(&statuses, HotkeyAction::CaptureAll).state, HotkeyState::Registered);
    press_shift_plus(parse_combo(FIRE_COMBO).unwrap().vk);
    let (action, count, probe) = rx.recv_timeout(Duration::from_secs(3)).expect("sink ran and returned");
    assert_eq!(action, HotkeyAction::CaptureAll);
    assert_eq!(count, statuses.len());
    assert_eq!(probe, HotkeyState::Registered);
    slot.lock().unwrap().take();
}

#[test]
fn first_run_scan_on_this_machine_leaves_every_binding_usable() {
    let _desktop = common::desktop_lock();
    let (manager, _fired) = start();
    let mut map = HotkeyMap::default();
    let statuses = manager.0.resolve_first_run(&mut map);
    println!("first-run bindings on this machine:");
    for s in &statuses {
        println!("  {:?}: {} -> {:?} (suggestion {:?})", s.action, s.combo, s.state, s.suggestion);
    }
    assert_eq!(statuses.len(), actions_of(&map).len());
    for (s, (action, combo)) in statuses.iter().zip(actions_of(&map)) {
        assert_eq!((s.action, &s.combo), (action, &combo), "statuses describe the resolved map");
        assert_ne!(s.state, HotkeyState::Invalid);
        assert_ne!(s.state, HotkeyState::Unbound);
        match s.state {
            HotkeyState::Registered => assert_eq!(manager.0.probe(&s.combo), HotkeyState::Registered),
            // Only possible when every alternative for the action is taken too.
            HotkeyState::Conflict => assert_eq!(s.suggestion, None, "{:?} had a free alternative", s.action),
            _ => {}
        }
    }
    assert!(
        ["PrintScreen", "Ctrl+Shift+S"].contains(&map.classic_snip.as_str())
            || status(&statuses, HotkeyAction::ClassicSnip).state == HotkeyState::Registered,
        "classic snip prefers PrintScreen, then Ctrl+Shift+S, then a free alternative: got {}",
        map.classic_snip
    );
}
