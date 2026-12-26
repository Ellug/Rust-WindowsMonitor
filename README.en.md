# WinMon

[한국어](README.md) · **English**

WinMon is a lightweight system monitor built with Rust for Windows 11 x64. See CPU, RAM, GPU, and VRAM usage and temperatures on the taskbar or desktop of any display.

![WinMon showing CPU, RAM, GPU, and VRAM readings](assets/WinMon.png)

## Usage

Run `WinMon.exe` without installing it. On first launch, WinMon prefers a secondary display. The menus are in Korean.

- **Move** · Drag the panel or right-click it and choose **모니터로 이동** to select a display.
- **Settings** · Right-click the panel or tray icon to adjust the size, set the refresh interval (default 2 seconds), or enable launch at sign-in.
- **Click through** · Enable **위치 잠금 및 클릭 통과** to click icons beneath the panel. Right-click the tray icon to unlock it.
- **Hide** · Click the tray icon to hide the panel and pause monitoring. Click again to resume.

## Temperatures

A dash (`–`) means the reading is unavailable. GPU and VRAM temperature support depends on the graphics card and driver.

For CPU and RAM temperatures, enable **Shared Memory Support** in [HWiNFO](https://www.hwinfo.com/). RAM modules need a temperature sensor. For CPU temperature alone, you can also run [Core Temp](https://www.alcpu.com/CoreTemp/).

## Build

Install stable Rust (MSVC), Visual Studio C++ Build Tools, and the Windows SDK. Run the following in PowerShell from the project root to create `dist\WinMon.exe`.

```powershell
.\build.ps1
```
