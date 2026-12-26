use crate::display::{Placement, POSITIONS};
use std::{env, fs, io, os::windows::ffi::OsStrExt, path::PathBuf, ptr::null_mut};
use windows_sys::{
    core::w,
    Win32::{Foundation::ERROR_SUCCESS, System::Registry::*},
};

pub const INTERVALS: [u32; 3] = [1, 2, 5];
pub const SCALES: [i32; 4] = [85, 100, 125, 150];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub monitor: String,
    pub placement: Placement,
    pub seconds: u32,
    pub scale: i32,
    pub locked: bool,
    pub direct_vram_temp: bool,
    pub windows_gpu: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            monitor: String::new(),
            placement: Placement::Preset(0),
            seconds: 2,
            scale: 100,
            locked: false,
            direct_vram_temp: true,
            windows_gpu: false,
        }
    }
}

impl Settings {
    fn path() -> io::Result<PathBuf> {
        env::var_os("LOCALAPPDATA")
            .map(|base| PathBuf::from(base).join("WinMon").join("settings.ini"))
            .ok_or_else(|| io::Error::other("LOCALAPPDATA"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(fs::read_to_string)
            .map(|s| Self::parse(&s))
            .unwrap_or_else(|_| Self {
                placement: Placement::Preset(usize::from(left_aligned_taskbar())),
                ..Self::default()
            })
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Self::path()?;
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, self.contents())
    }

    fn contents(&self) -> String {
        let place = match self.placement {
            Placement::Preset(i) => format!("preset {i}"),
            Placement::Bar(x) => format!("bar {x}"),
            Placement::Free(x, y) => format!("free {x} {y}"),
        };
        format!(
            "monitor={}\nposition={place}\nseconds={}\nscale={}\nlocked={}\ndirect_vram_temp={}\nwindows_gpu={}\n",
            self.monitor, self.seconds, self.scale, self.locked, self.direct_vram_temp, self.windows_gpu
        )
    }

    fn parse(input: &str) -> Self {
        let mut s = Self::default();
        for line in input.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "monitor" => s.monitor = value.to_owned(),
                "position" => {
                    let pos = |v: &str| v.parse::<i32>().unwrap_or(0).clamp(0, 10000);
                    match value.split_whitespace().collect::<Vec<_>>().as_slice() {
                        ["preset", i] if (pos(i) as usize) < POSITIONS.len() => {
                            s.placement = Placement::Preset(pos(i) as usize)
                        }
                        ["bar", x] => s.placement = Placement::Bar(pos(x)),
                        ["free", x, y] => s.placement = Placement::Free(pos(x), pos(y)),
                        _ => {}
                    }
                }
                "seconds" => {
                    if let Ok(v) = value.parse() {
                        if INTERVALS.contains(&v) {
                            s.seconds = v;
                        }
                    }
                }
                "scale" => {
                    if let Ok(v) = value.parse() {
                        if SCALES.contains(&v) {
                            s.scale = v;
                        }
                    }
                }
                "locked" => s.locked = value == "true",
                "direct_vram_temp" => s.direct_vram_temp = value != "false",
                "windows_gpu" => s.windows_gpu = value == "true",
                _ => {}
            }
        }
        s
    }
}

// On a left-aligned taskbar reserve the left side for the Start button.
fn left_aligned_taskbar() -> bool {
    let mut value = 1u32;
    let mut bytes = 4;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
            w!("TaskbarAl"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut bytes,
        )
    };
    result == ERROR_SUCCESS && value == 0
}

const RUN: *const u16 = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const NAME: *const u16 = w!("WinMon");

pub fn autostart() -> bool {
    let mut bytes = 0;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut bytes,
        ) == ERROR_SUCCESS
    }
}

// Only called when the user selects the login option in the popup menu.
pub fn toggle_autostart() -> io::Result<()> {
    let result = if autostart() {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) }
    } else {
        let mut path = vec![b'"' as u16];
        path.extend(env::current_exe()?.as_os_str().encode_wide());
        path.extend([b'"' as u16, 0]);
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                NAME,
                REG_SZ,
                path.as_ptr().cast(),
                (path.len() * 2) as u32,
            )
        }
    };
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_round_trip() {
        for placement in [
            Placement::Preset(4),
            Placement::Free(9789, 3),
            Placement::Bar(0),
        ] {
            let options = Settings {
                monitor: r"\\.\DISPLAY5".into(),
                placement,
                seconds: 5,
                scale: 125,
                locked: true,
                direct_vram_temp: false,
                windows_gpu: true,
            };
            assert_eq!(Settings::parse(&options.contents()), options);
        }
    }

    #[test]
    fn damaged_settings_cannot_start_busy_polling() {
        assert_eq!(
            Settings::parse("seconds=0\nposition=preset 88\nscale=900\nlocked=yes\n"),
            Settings::default()
        );
    }
}
