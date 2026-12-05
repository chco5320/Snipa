//! Native topmost click-through tooltip window so island hover labels protrude cleanly past
//! narrow horizontal or vertical island borders without being clipped to the WebView viewport.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
    HTTRANSPARENT, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
    WDA_EXCLUDEFROMCAPTURE, WM_MOUSEACTIVATE, WM_NCHITTEST, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::ipc::PhysRect;

use super::layout::dpi_scale;
use super::{render, win, State};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TooltipSide {
    Top,
    Bottom,
    Left,
    Right,
}

impl TooltipSide {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "top" => Self::Top,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Bottom,
        }
    }

    fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    fn fallbacks(self) -> [Self; 4] {
        match self {
            Self::Top | Self::Bottom => [self, self.opposite(), Self::Right, Self::Left],
            Self::Left | Self::Right => [self, self.opposite(), Self::Bottom, Self::Top],
        }
    }
}

fn fits_side(side: TooltipSide, anchor: PhysRect, tip_w: i32, tip_h: i32, work: PhysRect, gap: i32) -> bool {
    match side {
        TooltipSide::Right => anchor.right() + gap + tip_w <= work.right(),
        TooltipSide::Left => anchor.x - gap - tip_w >= work.x,
        TooltipSide::Bottom => anchor.bottom() + gap + tip_h <= work.bottom(),
        TooltipSide::Top => anchor.y - gap - tip_h >= work.y,
    }
}

/// Place a tooltip next to `anchor` on `preferred`, flipping to the opposite side if it would
/// cross the monitor work-area edge, and clamping on the cross axis so words are never cut off.
pub fn place_tooltip(
    anchor: PhysRect,
    tip_w: i32,
    tip_h: i32,
    work: PhysRect,
    gap: i32,
    preferred: TooltipSide,
) -> (i32, i32) {
    let side = preferred
        .fallbacks()
        .into_iter()
        .find(|&s| fits_side(s, anchor, tip_w, tip_h, work, gap))
        .unwrap_or(preferred);
    let raw_x = match side {
        TooltipSide::Right => anchor.right() + gap,
        TooltipSide::Left => anchor.x - gap - tip_w,
        TooltipSide::Top | TooltipSide::Bottom => anchor.x + (anchor.w - tip_w) / 2,
    };
    let raw_y = match side {
        TooltipSide::Bottom => anchor.bottom() + gap,
        TooltipSide::Top => anchor.y - gap - tip_h,
        TooltipSide::Left | TooltipSide::Right => anchor.y + (anchor.h - tip_h) / 2,
    };
    let margin = 2;
    let max_x = (work.right() - tip_w - margin).max(work.x);
    let max_y = (work.bottom() - tip_h - margin).max(work.y);
    let min_x = (work.x + margin).min(max_x);
    let min_y = (work.y + margin).min(max_y);
    (raw_x.clamp(min_x, max_x), raw_y.clamp(min_y, max_y))
}

pub struct TooltipWin {
    hwnd: HWND,
    shown: bool,
    excluded: bool,
}

impl TooltipWin {
    fn create() -> Option<Self> {
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT;
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                win::TOOLTIP_CLASS,
                windows::core::w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(win::instance()),
                None,
            )
            .ok()?
        };
        Some(Self { hwnd, shown: false, excluded: false })
    }

    fn ensure_excluded(&mut self, exclude: bool) {
        if !exclude || self.excluded {
            return;
        }
        unsafe {
            match SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE) {
                Ok(()) => self.excluded = true,
                Err(err) => tracing::warn!("SetWindowDisplayAffinity failed for tooltip window: {err}"),
            }
        }
    }

    fn hide(&mut self) {
        if self.shown {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.shown = false;
        }
    }

    fn destroy(self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

pub unsafe extern "system" fn tooltip_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

impl State {
    pub(super) fn show_tooltip(
        &mut self,
        anchor: PhysRect,
        text: String,
        shortcut: Option<String>,
        side: TooltipSide,
        dark: bool,
    ) {
        if text.trim().is_empty() {
            self.hide_tooltip();
            return;
        }
        if self.tooltip.is_none() {
            self.tooltip = TooltipWin::create();
        }
        let Some(tip) = self.tooltip.as_mut() else { return };
        let (work, dpi) = win::monitor_work_of(anchor);
        let pm = render::tooltip_sprite(&text, shortcut.as_deref(), dpi, dark, &self.fonts);
        let gap = (8.0 * dpi_scale(dpi)).round() as i32;
        let (x, y) = place_tooltip(anchor, pm.width() as i32, pm.height() as i32, work, gap, side);
        if !win::present(tip.hwnd, &pm, x, y) {
            return;
        }
        tip.ensure_excluded(self.options.exclude_from_capture);
        unsafe {
            let _ = SetWindowPos(
                tip.hwnd,
                Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        tip.shown = true;
    }

    pub(super) fn hide_tooltip(&mut self) {
        if let Some(tip) = self.tooltip.as_mut() {
            tip.hide();
        }
    }

    pub(super) fn destroy_tooltip(&mut self) {
        if let Some(tip) = self.tooltip.take() {
            tip.destroy();
        }
    }
}
