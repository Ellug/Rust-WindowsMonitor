//! Double-buffered GDI renderer. A small, reusable surface holds the last frame.
use crate::display::px;
use std::{cell::Cell, fmt, ptr::null};
use windows_sys::{
    core::w,
    Win32::{Foundation::*, Graphics::Gdi::*},
};

#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct Readings {
    pub cpu: Option<u8>,
    pub ram: Option<u8>,
    pub gpu: Option<u8>,
    pub cpu_temp: Option<i32>,
    pub ram_temp: Option<i32>,
    pub gpu_temp: Option<i32>,
    pub vram_temp: Option<i32>,
    // Used and total dedicated memory in tenths of a GiB.
    pub vram: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Default)]
pub struct Panel {
    pub dpi: i32,
    pub data: Readings,
}

thread_local! {
    // WM_PAINT can arrive inside a nested modal loop (dragging or popup menu).
    pub static PANEL: Cell<Panel> = Cell::new(Panel::default());
    static SURFACE: Cell<Option<Surface>> = const { Cell::new(None) };
}

/// Return the back buffer and its GDI handles when the panel goes to sleep.
pub fn release() {
    SURFACE.set(None);
}

const TEXT: u32 = 0xf5f7ff;
const BACKGROUND: u32 = 0x121720;
const BORDER: u32 = 0x374150;
const METER: u32 = 0x303947;
const STEP: i32 = 110;
const VRAM_WIDTH: i32 = 177;
const HEIGHT: i32 = 42;
const TEMP: u32 = 0xffbe72;
const MUTED: u32 = 0x909eb1;

fn rgb(hex: u32) -> u32 {
    hex.swap_bytes() >> 8
}

#[derive(Clone, Copy, PartialEq)]
enum Value {
    Percent(Option<u8>),
    Memory(Option<(u32, u32)>),
}

impl Readings {
    fn columns(self) -> [(Value, Option<i32>); 4] {
        [
            (Value::Percent(self.cpu), self.cpu_temp),
            (Value::Percent(self.ram), self.ram_temp),
            (Value::Percent(self.gpu), self.gpu_temp),
            (Value::Memory(self.vram), self.vram_temp),
        ]
    }
}

const COLUMNS: [(&str, u32, i32); 4] = [
    ("CPU", 0x54e5c1, STEP),
    ("RAM", 0x80bdff, STEP),
    ("GPU", 0xc4a2ff, STEP),
    ("VRAM", 0xff9eb2, VRAM_WIDTH),
];

#[derive(Clone, Copy)]
struct Field {
    x: i32,
    center: i32,
    align: u32,
    area: RECT,
}

fn fields(i: usize, dpi: i32) -> (Field, Field) {
    let left = 12 + STEP * i as i32;
    let right = left + COLUMNS[i].2 - 20;
    let top = Field {
        x: px(right, dpi),
        center: 11,
        align: TA_RIGHT,
        area: RECT {
            left: px(right - 56, dpi),
            top: px(2, dpi),
            right: px(right + 2, dpi),
            bottom: px(19, dpi),
        },
    };
    let bottom = Field {
        x: px(left, dpi),
        center: 28,
        align: TA_LEFT,
        area: RECT {
            left: px(left - 2, dpi),
            top: top.area.bottom,
            right: top.area.right,
            bottom: px(HEIGHT - 2, dpi),
        },
    };
    (top, bottom)
}

impl Panel {
    pub fn size(self) -> (i32, i32) {
        let width = STEP * 3 + VRAM_WIDTH + 4;
        (px(width, self.dpi), px(HEIGHT, self.dpi))
    }

    /// Invalidate once for all changed columns. Windows clips the blit to this region.
    pub fn changed_rect(self, next: &Readings) -> RECT {
        let old = self.data.columns();
        let mut r = RECT::default();
        let mut include = |area: RECT| {
            if r.right == 0 {
                r = area;
            } else {
                r.left = r.left.min(area.left);
                r.top = r.top.min(area.top);
                r.right = r.right.max(area.right);
                r.bottom = r.bottom.max(area.bottom);
            }
        };
        for (i, (value, temp)) in next.columns().into_iter().enumerate() {
            let (top, bottom) = fields(i, self.dpi);
            if old[i].0 != value {
                include(bottom.area);
            }
            if old[i].1 != temp {
                include(top.area);
            }
        }
        r
    }

    pub unsafe fn draw(self, target: HDC) {
        if self.dpi <= 0 || target.is_null() {
            return;
        }
        // Never hold a borrow across Win32 calls, which may re-enter the renderer.
        let cached = SURFACE.take().filter(|s| s.dpi == self.dpi);
        let Some(mut surface) = cached.or_else(|| Surface::new(target, self)) else {
            return;
        };
        surface.update(self.data);
        let (width, height) = self.size();
        if BitBlt(target, 0, 0, width, height, surface.dc, 0, 0, SRCCOPY) != 0 {
            SURFACE.set(Some(surface));
        }
    }
}

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    dpi: i32,
    label: Font,
    value: Font,
    detail: Font,
    last: Option<Readings>,
}

struct Font {
    handle: HFONT,
    height: i32,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            // Release all selected objects before deleting the handles.
            DeleteDC(self.dc);
            for obj in [
                self.bitmap,
                self.label.handle,
                self.detail.handle,
                self.value.handle,
            ] {
                if !obj.is_null() {
                    DeleteObject(obj);
                }
            }
        }
    }
}

impl Surface {
    unsafe fn new(target: HDC, panel: Panel) -> Option<Self> {
        let (width, height) = panel.size();
        let dpi = panel.dpi;
        let dc = CreateCompatibleDC(target);
        if dc.is_null() {
            return None;
        }
        let font = |points, weight| {
            let handle = CreateFontW(
                -px(points, dpi),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                w!("Segoe UI"),
            );
            SelectObject(dc, handle);
            let mut metrics = TEXTMETRICW::default();
            GetTextMetricsW(dc, &mut metrics);
            Font {
                handle,
                height: metrics.tmHeight,
            }
        };
        let s = Self {
            dc,
            bitmap: CreateCompatibleBitmap(target, width, height),
            dpi,
            label: font(12, 700),
            detail: font(13, 600),
            value: font(15, 600),
            last: None,
        };
        if s.bitmap.is_null() || SelectObject(dc, s.bitmap).is_null() {
            return None;
        }
        SetBkMode(dc, TRANSPARENT as i32);
        SetBkColor(dc, rgb(BACKGROUND));
        SelectObject(dc, GetStockObject(DC_BRUSH));
        SelectObject(dc, GetStockObject(DC_PEN));
        SetDCPenColor(dc, rgb(BORDER));
        SetDCBrushColor(dc, rgb(BACKGROUND));
        let corner = px(16, dpi);
        FillRect(
            dc,
            &RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            GetStockObject(DC_BRUSH),
        );
        RoundRect(dc, 0, 0, width, height, corner, corner);
        for i in 1..=3 {
            let x = px(2 + STEP * i, dpi);
            let divider = RECT {
                left: x,
                top: px(8, dpi),
                right: x + px(1, dpi),
                bottom: px(HEIGHT - 8, dpi),
            };
            SetDCBrushColor(dc, rgb(METER));
            FillRect(dc, &divider, GetStockObject(DC_BRUSH));
        }
        Some(s)
    }

    unsafe fn update(&mut self, data: Readings) {
        if self.last == Some(data) {
            return;
        }
        let old = self.last.map(Readings::columns);
        for (i, (value, temp)) in data.columns().into_iter().enumerate() {
            let (label, color, step) = COLUMNS[i];
            let x = 12 + STEP * i as i32;
            let end = x + step - 20;
            let (top, bottom) = fields(i, self.dpi);
            if old.is_none() {
                let title = Field {
                    x: bottom.x,
                    center: top.center,
                    align: TA_LEFT,
                    area: RECT::default(),
                };
                self.text(title, &self.label, color, format_args!("{label}"));
            }
            if old.is_none_or(|old| old[i].1 != temp) {
                if let Some(n) = temp {
                    self.text(top, &self.detail, TEMP, format_args!("{n}°C"));
                } else {
                    self.text(top, &self.detail, MUTED, format_args!("–"));
                }
            }
            if old.is_none_or(|old| old[i].0 != value) {
                match value {
                    Value::Percent(load) => {
                        if let Some(n) = load {
                            self.text(bottom, &self.value, TEXT, format_args!("{n}%"));
                        } else {
                            self.text(bottom, &self.value, TEXT, format_args!("–%"));
                        }
                        self.bar(x + 49, end, load, color);
                    }
                    Value::Memory(memory) => self.vram(x, end, memory, color, bottom),
                }
            }
        }
        self.last = Some(data);
    }

    unsafe fn text(&self, field: Field, font: &Font, color: u32, text: fmt::Arguments) -> usize {
        let mut buf = Text::default();
        let _ = fmt::write(&mut buf, text);
        // One batched GDI operation clears the old glyphs and writes the new text.
        let y = (px(field.center * 2, self.dpi) - font.height) / 2;
        SelectObject(self.dc, font.handle);
        SetTextAlign(self.dc, field.align);
        SetTextColor(self.dc, rgb(color));
        let options = if field.area.right == 0 {
            0
        } else {
            ETO_OPAQUE | ETO_CLIPPED
        };
        ExtTextOutW(
            self.dc,
            field.x,
            y,
            options,
            &field.area,
            buf.units.as_ptr(),
            buf.len as u32,
            null(),
        );
        buf.len
    }

    unsafe fn bar(&self, x: i32, end: i32, load: Option<u8>, color: u32) {
        let mut bar = RECT {
            left: px(x, self.dpi),
            right: px(end, self.dpi),
            top: px(27, self.dpi),
            bottom: px(31, self.dpi),
        };
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(self.dc, rgb(METER));
        FillRect(self.dc, &bar, brush);
        if let Some(v @ 1..) = load {
            bar.right = bar.left + (((bar.right - bar.left) * i32::from(v) + 50) / 100).max(1);
            SetDCBrushColor(self.dc, rgb(color));
            FillRect(self.dc, &bar, brush);
        }
    }

    unsafe fn vram(&self, x: i32, end: i32, memory: Option<(u32, u32)>, color: u32, bottom: Field) {
        let mut load = None;
        let len = match memory {
            Some((used, total)) if total > 0 => {
                load = Some(
                    ((u64::from(used) * 100 + u64::from(total / 2)) / u64::from(total)).min(100)
                        as u8,
                );
                self.text(
                    bottom,
                    &self.detail,
                    TEXT,
                    format_args!(
                        "{}.{} / {}.{} GiB",
                        used / 10,
                        used % 10,
                        total / 10,
                        total % 10
                    ),
                )
            }
            _ => self.text(bottom, &self.detail, TEXT, format_args!("– / – GiB")),
        };
        if len <= 15 {
            self.bar(x + 113, end, load, color);
        }
    }
}

/// Format integers straight into a bounded stack buffer for ExtTextOutW.
#[derive(Default)]
struct Text {
    units: [u16; 24],
    len: usize,
}

impl fmt::Write for Text {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for ch in text.encode_utf16() {
            *self.units.get_mut(self.len).ok_or(fmt::Error)? = ch;
            self.len += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalidation_covers_only_the_changed_rows_and_columns() {
        for dpi in [82, 96, 120, 144, 192, 288] {
            let panel = Panel {
                dpi,
                data: Readings::default(),
            };
            let mut next = panel.data;
            assert_eq!(panel.changed_rect(&next).right, 0);

            next.vram_temp = Some(58);
            let r = panel.changed_rect(&next);
            assert!(r.left > px(3 * STEP, dpi));
            assert_eq!(r.bottom, px(19, dpi));

            next.cpu = Some(100);
            let both = panel.changed_rect(&next);
            assert_eq!(both.left, px(10, dpi));
            assert_eq!(both.right, r.right);
            assert_eq!(both.top, r.top);
            assert_eq!(both.bottom, px(HEIGHT - 2, dpi));

            // If a sensor disappears, invalidate its old glyphs as well.
            let prior = Panel { dpi, data: next };
            next.vram_temp = None;
            let cleared = prior.changed_rect(&next);
            assert_eq!((cleared.left, cleared.right), (r.left, r.right));
            assert_eq!((cleared.top, cleared.bottom), (r.top, r.bottom));
        }
    }

    #[test]
    fn stack_text_retains_the_degree_symbol_and_memory_units() {
        for s in ["–", "100%", "124°C", "127.9 / 128.0 GiB"] {
            let mut text = Text::default();
            fmt::write(&mut text, format_args!("{s}")).unwrap();
            assert_eq!(String::from_utf16(&text.units[..text.len]).unwrap(), s);
        }
    }
}
