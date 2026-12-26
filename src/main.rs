#![windows_subsystem = "windows"]

mod display;
mod gpu;
mod menu;
mod nvidia;
mod panel;
mod sampler;
mod settings;
mod system;

use display::{px, Display};
use menu::Action;
use panel::PANEL;
use sampler::Sampler;
use settings::Settings;
use std::{
    cell::Cell,
    mem::size_of,
    ptr::{null, null_mut},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{
            LibraryLoader::GetModuleHandleW,
            Power::{
                RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
                POWERBROADCAST_SETTING,
            },
            SystemServices::GUID_SESSION_DISPLAY_STATUS,
            Threading::CreateMutexW,
        },
        UI::{HiDpi::*, Shell::*, WindowsAndMessaging::*},
    },
};

const CLASS: *const u16 = w!("RustWinMon.Panel.1");
const TRAY: u32 = WM_APP + 1;
const SAMPLE: u32 = WM_APP + 2;
const DROPPED: u32 = WM_APP + 3;
const REPOSITION: u32 = WM_APP + 4;
const TOGGLE: u32 = WM_APP + 5;
const MENU: u32 = WM_APP + 6;
const RESTORE: u32 = WM_APP + 7;
const SHELL_READY: u32 = WM_APP + 8;

thread_local! {
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static MOVING: Cell<bool> = const { Cell::new(false) };
    static DISPLAY_ON: Cell<bool> = const { Cell::new(true) };
}

unsafe fn notify(hwnd: HWND, command: u32) -> bool {
    let mut icon = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: TRAY,
        hIcon: LoadImageW(
            GetModuleHandleW(null()),
            1usize as _,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        ),
        ..Default::default()
    };
    for (slot, ch) in icon
        .szTip
        .iter_mut()
        .zip("WinMon  ·  클릭해서 표시/숨기기  ·  우클릭으로 설정".encode_utf16())
    {
        *slot = ch;
    }
    Shell_NotifyIconW(command, &icon) != 0
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Keep mutable application state in the outer message loop. In particular,
    // SetWindowPos and popup menus can reenter this procedure synchronously.
    let event = match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            PANEL.get().draw(dc);
            EndPaint(hwnd, &ps);
            return 0;
        }
        WM_PRINTCLIENT => {
            PANEL.get().draw(wp as HDC);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_POWERBROADCAST if wp == PBT_POWERSETTINGCHANGE as usize && lp != 0 => {
            // Session display state is a DWORD. Copy it before returning to Windows.
            let status = &*(lp as *const POWERBROADCAST_SETTING);
            if status.PowerSetting.data1 == GUID_SESSION_DISPLAY_STATUS.data1
                && status.DataLength == 4
            {
                DISPLAY_ON.set(status.Data[0] != 0);
                PostMessageW(hwnd, WM_NULL, 0, 0);
            }
            return 1;
        }
        WM_NCHITTEST => return HTCAPTION as isize,
        WM_NCLBUTTONDBLCLK => return 0,
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as isize,
        WM_ENTERSIZEMOVE => {
            MOVING.set(true);
            return 0;
        }
        WM_EXITSIZEMOVE => {
            MOVING.set(false);
            DROPPED
        }
        WM_NCRBUTTONUP | WM_RBUTTONUP | WM_CONTEXTMENU => MENU,
        TRAY => match lp as u32 {
            WM_LBUTTONUP | NIN_SELECT => TOGGLE,
            WM_RBUTTONUP | WM_CONTEXTMENU => MENU,
            _ => return 0,
        },
        WM_DPICHANGED if MOVING.get() => return 0,
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_DPICHANGED => REPOSITION,
        WM_CLOSE | WM_DESTROY => {
            PostQuitMessage(0);
            return 0;
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.get() => SHELL_READY,
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    };
    PostMessageW(hwnd, event, 0, 0);
    0
}

unsafe fn create_window() -> HWND {
    let module = GetModuleHandleW(null());
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        lpszClassName: CLASS,
        hInstance: module,
        hCursor: LoadCursorW(null_mut(), IDC_SIZEALL),
        hIcon: LoadIconW(module, 1usize as _),
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        return null_mut();
    }
    TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
    CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
        CLASS,
        w!("WinMon"),
        WS_POPUP,
        0,
        0,
        1,
        1,
        null_mut(),
        null_mut(),
        module,
        null(),
    )
}

unsafe fn set_position(hwnd: HWND, settings: &Settings, screens: &[Display]) {
    let Some(screen) = display::choose(screens, &settings.monitor) else {
        return;
    };
    let mut panel = PANEL.get();
    panel.dpi = screen.dpi * settings.scale / 100;
    PANEL.set(panel);
    let (width, height) = panel.size();
    let (x, y) = screen.position(settings.placement, (width, height));
    let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let transparent = (WS_EX_LAYERED | WS_EX_TRANSPARENT) as isize;
    let new_style = if settings.locked {
        style | transparent
    } else {
        style & !transparent
    };
    if new_style != style {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
        if settings.locked {
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
        }
    }
    SetWindowPos(hwnd, HWND_TOPMOST, x, y, width, height, SWP_NOACTIVATE);
    let corner = px(16, panel.dpi);
    let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, corner, corner);
    if !region.is_null() && SetWindowRgn(hwnd, region, 1) == 0 {
        DeleteObject(region);
    }
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn save_drop(hwnd: HWND, settings: &mut Settings, screens: &[Display]) {
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect) == 0 {
        return;
    }
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut info) == 0 {
        return;
    }
    if let Some(screen) = screens
        .iter()
        .find(|s| s.bounds.left == info.rcMonitor.left && s.bounds.top == info.rcMonitor.top)
    {
        let mut panel = PANEL.get();
        panel.dpi = screen.dpi * settings.scale / 100;
        settings.monitor.clone_from(&screen.id);
        settings.placement = screen.dropped(rect, panel.size());
    }
}

// Explorer can raise its taskbar above a topmost window. Only raise the
// panel again when the object covering its center is actually a taskbar.
unsafe fn check_taskbar(hwnd: HWND, locked: bool) {
    let mut r = RECT::default();
    if GetWindowRect(hwnd, &mut r) == 0 {
        return;
    }
    let top = WindowFromPoint(POINT {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    });
    if top == hwnd || top.is_null() {
        return;
    }
    let root = GetAncestor(top, GA_ROOT);
    if locked && GetForegroundWindow() != root {
        return;
    }
    let mut buffer = [0u16; 64];
    let n = GetClassNameW(root, buffer.as_mut_ptr(), buffer.len() as i32);
    if buffer[..n as usize]
        .iter()
        .copied()
        .eq("Shell_TrayWnd".encode_utf16())
        || buffer[..n as usize]
            .iter()
            .copied()
            .eq("Shell_SecondaryTrayWnd".encode_utf16())
    {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
    }
}

unsafe fn warn(message: &str) {
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    MessageBoxW(
        null_mut(),
        text.as_ptr(),
        w!("WinMon"),
        MB_OK | MB_ICONWARNING,
    );
}

unsafe fn run(hwnd: HWND) {
    let mut settings = Settings::load();
    let mut screens = display::list();
    let mut tray = notify(hwnd, NIM_ADD);
    if !tray {
        settings.locked = false;
    }
    set_position(hwnd, &settings, &screens);
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        0,
        0,
        0,
        0,
        SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
    );
    let mut visible = true;
    let power = RegisterPowerSettingNotification(
        hwnd,
        &GUID_SESSION_DISPLAY_STATUS,
        DEVICE_NOTIFY_WINDOW_HANDLE,
    );
    let mut display_on = true;
    let sampler = Sampler::start(hwnd, &settings);
    let mut msg = MSG::default();

    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
        if display_on != DISPLAY_ON.get() {
            display_on = DISPLAY_ON.get();
            if !display_on {
                panel::release();
            }
            if visible {
                sampler.configure(&settings, display_on);
            }
        }
        match msg.message {
            SAMPLE => {
                if !visible || !display_on {
                    continue;
                }
                let mut panel = PANEL.get();
                let latest = sampler.latest();
                if panel.data != latest {
                    let dirty = panel.changed_rect(&latest);
                    panel.data = latest;
                    PANEL.set(panel);
                    InvalidateRect(hwnd, &dirty, 0);
                }
                check_taskbar(hwnd, settings.locked);
                continue;
            }
            REPOSITION | SHELL_READY => {
                panel::release();
                if msg.message == SHELL_READY {
                    tray = notify(hwnd, NIM_ADD) || notify(hwnd, NIM_MODIFY);
                    if !tray {
                        settings.locked = false;
                    }
                }
                screens = display::list();
                set_position(hwnd, &settings, &screens);
                continue;
            }
            DROPPED | TOGGLE | MENU | RESTORE => {}
            _ => {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                continue;
            }
        }

        let old_settings = settings.clone();
        let action = match msg.message {
            DROPPED => {
                screens = display::list();
                save_drop(hwnd, &mut settings, &screens);
                Action::Move
            }
            TOGGLE => Action::Toggle,
            MENU => {
                screens = display::list();
                menu::show(hwnd, &mut settings, visible, &screens)
            }
            RESTORE => {
                if !tray {
                    tray = notify(hwnd, NIM_ADD);
                }
                Action::Move
            }
            _ => unreachable!(),
        };

        let was_visible = visible;
        match action {
            Action::Cancel => continue,
            Action::Quit => break,
            Action::Startup => {
                if let Err(e) = settings::toggle_autostart() {
                    warn(&format!("로그인 설정을 변경할 수 없습니다.\n{e}"));
                }
                continue;
            }
            Action::Toggle => visible = !visible,
            Action::Move => visible = true,
            Action::Changed => {}
        }
        if !tray && (!visible || settings.locked) {
            tray = notify(hwnd, NIM_ADD) || notify(hwnd, NIM_MODIFY);
            if !tray {
                warn("알림 영역 아이콘을 만들 수 없어 표시창을 숨기거나 잠글 수 없습니다.");
                visible = true;
                settings.locked = false;
            }
        }
        if visible {
            set_position(hwnd, &settings, &screens);
            if !was_visible {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        } else {
            ShowWindow(hwnd, SW_HIDE);
            panel::release();
        }
        if display_on
            && (visible != was_visible
                || old_settings.seconds != settings.seconds
                || old_settings.direct_vram_temp != settings.direct_vram_temp
                || old_settings.windows_gpu != settings.windows_gpu)
        {
            sampler.configure(&settings, visible);
        }
        if old_settings != settings {
            if let Err(e) = settings.save() {
                warn(&format!("설정을 저장할 수 없습니다.\n{e}"));
            }
        }
    }
    drop(sampler);
    if power != 0 {
        UnregisterPowerSettingNotification(power);
    }
    notify(hwnd, NIM_DELETE);
    panel::release();
    DestroyWindow(hwnd);
}

fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let guard = CreateMutexW(null(), 0, w!(r"Local\RustWinMon.Panel.1"));
        if !guard.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            let hwnd = FindWindowW(CLASS, null());
            if !hwnd.is_null() {
                PostMessageW(hwnd, RESTORE, 0, 0);
            }
            CloseHandle(guard);
            return;
        }
        let hwnd = create_window();
        if hwnd.is_null() {
            warn("WinMon 표시창을 만들 수 없습니다.");
        } else {
            run(hwnd);
        }
        if !guard.is_null() {
            CloseHandle(guard);
        }
    }
}
