# WinMon

**한국어** · [English](README.en.md)

Rust로 만든 Windows 11 x64용 경량 시스템 모니터입니다. 원하는 화면의 작업표시줄이나 바탕화면에서 CPU, RAM, GPU, VRAM 사용량과 온도를 확인하세요.

![WinMon에서 CPU, RAM, GPU, VRAM을 표시한 모습](assets/WinMon.png)

## 사용법

설치 없이 `WinMon.exe`를 실행하세요. 첫 실행 시 보조 모니터가 있으면 그쪽에 표시됩니다.

- **이동** · 패널을 드래그하거나 우클릭 후 **모니터로 이동**을 선택하세요.
- **설정** · 패널이나 트레이 아이콘을 우클릭하면 크기, 갱신 간격(기본 2초), 로그인 시 자동 실행을 바꿀 수 있습니다.
- **클릭 통과** · **위치 잠금 및 클릭 통과**를 켜면 아래 아이콘을 클릭할 수 있습니다. 잠금은 트레이 아이콘을 우클릭해 해제하세요.
- **숨기기** · 트레이 아이콘을 클릭하면 측정이 멈추고 패널이 숨겨집니다. 다시 클릭하면 측정을 재개합니다.

## 온도

`–`는 센서 값을 읽을 수 없다는 뜻입니다. GPU와 VRAM 온도는 그래픽 카드와 드라이버에 따라 지원 여부가 달라집니다.

CPU와 RAM 온도를 보려면 [HWiNFO](https://www.hwinfo.com/)에서 **Shared Memory Support**를 켜세요. RAM에는 온도 센서가 있어야 합니다. CPU만 필요하면 [Core Temp](https://www.alcpu.com/CoreTemp/)를 실행해도 됩니다.

## 빌드

Rust 안정 버전(MSVC), Visual Studio C++ Build Tools, Windows SDK가 필요합니다. 프로젝트 루트에서 다음 명령을 실행하면 `dist\WinMon.exe`가 생성됩니다.

```powershell
.\build.ps1
```
