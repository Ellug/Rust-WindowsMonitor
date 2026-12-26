use crate::{
    display::{self, Placement, POSITIONS},
    settings::{self, Settings, INTERVALS, SCALES},
};
use std::ptr::null;
use windows_sys::Win32::{Foundation::*, UI::WindowsAndMessaging::*};

pub enum Action {
    Toggle,
    Quit,
    Startup,
    Changed,
    Move,
    Cancel,
}

const TOGGLE: usize = 1;
const LOCK: usize = 2;
const STARTUP: usize = 3;
const QUIT: usize = 4;
const VRAM_TEMP: usize = 5;
const WINDOWS_GPU: usize = 6;
const POSITION: usize = 10;
const INTERVAL: usize = 20;
const SCALE: usize = 30;
const MONITOR: usize = 100;

unsafe fn add(menu: HMENU, flags: u32, id: usize, text: &str) {
    let text: Vec<_> = text.encode_utf16().chain([0]).collect();
    AppendMenuW(menu, flags, id, text.as_ptr());
}

fn check(checked: bool) -> u32 {
    if checked {
        MF_CHECKED
    } else {
        MF_STRING
    }
}

unsafe fn submenu(menu: HMENU, name: &str) -> HMENU {
    let sub = CreatePopupMenu();
    add(menu, MF_POPUP, sub as usize, name);
    sub
}

pub unsafe fn show(
    window: HWND,
    options: &mut Settings,
    visible: bool,
    monitors: &[display::Display],
) -> Action {
    let current = display::choose(monitors, &options.monitor);
    let menu = CreatePopupMenu();
    add(
        menu,
        MF_STRING,
        TOGGLE,
        if visible {
            "표시창 숨기기"
        } else {
            "표시창 보이기"
        },
    );
    let screen = submenu(menu, "모니터로 이동");
    if let Some(primary) = monitors
        .iter()
        .find(|d| d.primary)
        .or_else(|| monitors.first())
    {
        for (index, m) in monitors.iter().enumerate() {
            add(
                screen,
                check(current.is_some_and(|v| v.id == m.id)),
                MONITOR + index,
                &m.description(primary),
            );
        }
    }
    let place = submenu(menu, "화면 내 위치");
    for (index, name) in POSITIONS.iter().enumerate() {
        if index == 2 {
            AppendMenuW(place, MF_SEPARATOR, 0, null());
        }
        add(
            place,
            check(options.placement == Placement::Preset(index)),
            POSITION + index,
            name,
        );
    }
    if !matches!(options.placement, Placement::Preset(_)) {
        add(place, MF_CHECKED | MF_GRAYED, 0, "직접 배치");
    }
    add(menu, check(options.locked), LOCK, "위치 잠금 및 클릭 통과");
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let scale = submenu(menu, "표시 크기");
    for (index, v) in SCALES.iter().enumerate() {
        add(
            scale,
            check(*v == options.scale),
            SCALE + index,
            &format!("{v}%"),
        );
    }
    let interval = submenu(menu, "새로 고침 간격");
    for (index, v) in INTERVALS.iter().enumerate() {
        add(
            interval,
            check(*v == options.seconds),
            INTERVAL + index,
            &format!("{v}초"),
        );
    }
    let sensors = submenu(menu, "GPU 및 온도 센서");
    let readings = crate::panel::PANEL.get().data;
    for (name, value, hint) in [
        ("CPU", readings.cpu_temp, "HWiNFO 또는 Core Temp 필요"),
        ("RAM", readings.ram_temp, "HWiNFO와 메모리 센서 필요"),
        ("GPU", readings.gpu_temp, "온도 정보 없음"),
        ("VRAM", readings.vram_temp, "온도 정보 없음"),
    ] {
        let label = value
            .map(|t| format!("{t}°C"))
            .unwrap_or_else(|| hint.to_string());
        add(sensors, MF_GRAYED, 0, &format!("{name}\t{label}"));
    }
    AppendMenuW(sensors, MF_SEPARATOR, 0, null());
    add(
        sensors,
        check(options.windows_gpu),
        WINDOWS_GPU,
        "Windows 기준 GPU 사용률",
    );
    add(
        sensors,
        check(options.direct_vram_temp),
        VRAM_TEMP,
        "NVIDIA VRAM 온도 직접 읽기",
    );
    add(
        menu,
        check(settings::autostart()),
        STARTUP,
        "로그인할 때 자동 실행",
    );
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    add(menu, MF_STRING, QUIT, "WinMon 종료");

    let mut pt = POINT::default();
    GetCursorPos(&mut pt);
    SetForegroundWindow(window);
    let id = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        window,
        null(),
    ) as usize;
    PostMessageW(window, WM_NULL, 0, 0);
    DestroyMenu(menu);

    match id {
        TOGGLE => return Action::Toggle,
        QUIT => return Action::Quit,
        STARTUP => return Action::Startup,
        LOCK => options.locked = !options.locked,
        VRAM_TEMP => options.direct_vram_temp = !options.direct_vram_temp,
        WINDOWS_GPU => options.windows_gpu = !options.windows_gpu,
        POSITION..INTERVAL if id - POSITION < POSITIONS.len() => {
            if let Some(d) = current {
                options.monitor.clone_from(&d.id);
            }
            options.placement = Placement::Preset(id - POSITION);
            return Action::Move;
        }
        INTERVAL..SCALE if id - INTERVAL < INTERVALS.len() => {
            options.seconds = INTERVALS[id - INTERVAL]
        }
        SCALE..MONITOR if id - SCALE < SCALES.len() => options.scale = SCALES[id - SCALE],
        MONITOR.. if id - MONITOR < monitors.len() => {
            options.monitor.clone_from(&monitors[id - MONITOR].id);
            return Action::Move;
        }
        _ => return Action::Cancel,
    }
    Action::Changed
}
