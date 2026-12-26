use std::mem::size_of;
use std::ptr::{null, null_mut};

use windows_sys::Win32::{
    Foundation::{LPARAM, RECT},
    Graphics::Gdi::*,
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::MONITORINFOF_PRIMARY,
    },
};

pub const POSITIONS: [&str; 6] = [
    "작업표시줄 왼쪽",
    "작업표시줄 오른쪽",
    "왼쪽 위",
    "오른쪽 위",
    "왼쪽 아래",
    "오른쪽 아래",
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Placement {
    Preset(usize),
    // Distance along the available travel in each axis, in ten-thousandths.
    Free(i32, i32),
    Bar(i32),
}

pub struct Display {
    pub id: String,
    pub bounds: RECT,
    work: RECT,
    pub primary: bool,
    pub dpi: i32,
}

impl Display {
    pub fn description(&self, primary: &Display) -> String {
        let b = self.bounds;
        let anchor = primary.bounds;
        let x = b.left + b.right - anchor.left - anchor.right;
        let y = b.top + b.bottom - anchor.top - anchor.bottom;
        let direction = match (x.abs() > y.abs(), x < 0, y < 0) {
            _ if self.primary => "주 화면",
            (true, true, _) => "왼쪽",
            (true, false, _) => "오른쪽",
            (false, _, true) => "위쪽",
            _ => "아래쪽",
        };
        let id = self.id.trim_start_matches(r"\\.\DISPLAY");
        format!(
            "화면 {id}   {direction}   {} × {}",
            b.right - b.left,
            b.bottom - b.top
        )
    }

    fn bar(&self, height: i32) -> Option<i32> {
        let b = self.bounds;
        let w = self.work;
        for (start, end) in [(w.bottom, b.bottom), (b.top, w.top)] {
            // Ignore large desktop reservations and auto-hidden bars.
            if (height..=px(112, self.dpi)).contains(&(end - start)) {
                return Some(start + (end - start - height) / 2);
            }
        }
        None
    }

    pub fn position(&self, place: Placement, (width, height): (i32, i32)) -> (i32, i32) {
        let b = self.bounds;
        let w = self.work;
        let x_travel = (b.right - b.left - width).max(0);
        let y_travel = (b.bottom - b.top - height).max(0);
        let gap = px(12, self.dpi);
        let (x, y) = match place {
            Placement::Free(x, y) => (b.left + scale(x, x_travel), b.top + scale(y, y_travel)),
            Placement::Bar(x) => (
                b.left + scale(x, x_travel),
                self.bar(height).unwrap_or(w.bottom - gap - height),
            ),
            Placement::Preset(index) => {
                let left = index % 2 == 0;
                if let Some(y) = self.bar(height).filter(|_| index < 2) {
                    // Leave room for widgets, clock and system tray.
                    let x = if left {
                        w.left + if self.primary { px(164, self.dpi) } else { gap }
                    } else {
                        w.right - width - px(if self.primary { 320 } else { 112 }, self.dpi)
                    };
                    (x, y)
                } else {
                    let x = if left {
                        w.left + gap
                    } else {
                        w.right - gap - width
                    };
                    let y = if matches!(index, 2 | 3) {
                        w.top + gap
                    } else {
                        w.bottom - gap - height
                    };
                    (x, y)
                }
            }
        };
        (
            x.clamp(b.left, b.left + x_travel),
            y.clamp(b.top, b.top + y_travel),
        )
    }

    pub fn dropped(&self, rect: RECT, (width, height): (i32, i32)) -> Placement {
        let b = self.bounds;
        let x = fraction(rect.left - b.left, b.right - b.left - width);
        let center = (rect.top + rect.bottom) / 2;
        if let Some(bar) = self.bar(height) {
            if (center - bar - height / 2).abs() <= height / 2 + px(5, self.dpi) {
                return Placement::Bar(x);
            }
        }
        Placement::Free(x, fraction(rect.top - b.top, b.bottom - b.top - height))
    }
}

pub fn px(value: i32, dpi: i32) -> i32 {
    (value * dpi + 48) / 96
}

fn scale(fraction: i32, travel: i32) -> i32 {
    (fraction.clamp(0, 10000) * travel + 5000) / 10000
}

fn fraction(offset: i32, travel: i32) -> i32 {
    if travel <= 0 {
        0
    } else {
        (offset.clamp(0, travel) * 10000 + travel / 2) / travel
    }
}

pub fn choose<'a>(displays: &'a [Display], id: &str) -> Option<&'a Display> {
    displays
        .iter()
        .find(|d| d.id == id)
        .or_else(|| {
            displays
                .iter()
                .filter(|d| !d.primary)
                .min_by_key(|d| (d.bounds.top.abs(), d.bounds.left.abs(), d.bounds.left))
        })
        .or_else(|| displays.first())
}

pub fn list() -> Vec<Display> {
    unsafe extern "system" fn add(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(monitor, &mut info.monitorInfo) != 0 {
            let len = info
                .szDevice
                .iter()
                .position(|&v| v == 0)
                .unwrap_or(info.szDevice.len());
            let (mut dpi, mut y) = (96, 96);
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y);
            (*(data as *mut Vec<Display>)).push(Display {
                id: String::from_utf16_lossy(&info.szDevice[..len]),
                bounds: info.monitorInfo.rcMonitor,
                work: info.monitorInfo.rcWork,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                dpi: (dpi as i32).clamp(96, 768),
            });
        }
        1
    }
    let mut displays: Vec<Display> = Vec::new();
    // EnumDisplayMonitors invokes the callback synchronously.
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(add),
            &mut displays as *mut _ as isize,
        );
    }
    displays.sort_by(|a, b| a.id.cmp(&b.id));
    displays
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(left: i32, top: i32, primary: bool) -> Display {
        let bounds = RECT {
            left,
            top,
            right: left + 1920,
            bottom: top + 1080,
        };
        Display {
            id: format!("{left}/{top}"),
            bounds,
            primary,
            dpi: 96,
            work: RECT {
                bottom: bounds.bottom - 48,
                ..bounds
            },
        }
    }

    #[test]
    fn prefers_a_secondary_and_uses_negative_coordinates() {
        let screens = [
            monitor(0, 0, true),
            monitor(-1920, 0, false),
            monitor(0, -1080, false),
        ];
        let d = choose(&screens, "disconnected").unwrap();
        assert_eq!(d.position(Placement::Preset(0), (310, 36)), (-1908, 1038));
        assert_eq!(choose(&screens, "0/-1080").unwrap().bounds.top, -1080);
        assert!(choose(&screens[..1], "missing").unwrap().primary);
    }

    #[test]
    fn remembers_a_drop_and_clamps_to_the_display() {
        let mut d = monitor(-1920, -1080, false);
        let size = (320, 36);
        let r = RECT {
            left: -1111,
            top: -666,
            right: -791,
            bottom: -630,
        };
        assert_eq!(d.position(d.dropped(r, size), size), (r.left, r.top));
        let p = d.dropped(
            RECT {
                top: -38,
                bottom: -2,
                ..r
            },
            size,
        );
        assert!(matches!(p, Placement::Bar(_)));
        assert_eq!(d.position(p, size), (r.left, -42));
        d.work = d.bounds;
        assert_eq!(d.position(p, size), (r.left, -48));
        assert_eq!(d.position(Placement::Free(-10, 20000), size), (-1920, -36));
    }
}
