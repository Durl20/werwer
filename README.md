# PhoneVR — Низколатентный SteamVR драйвер и Android VR-клиент

Система для превращения Android-смартфона в полноценный PC VR-шлем для SteamVR без микрофризов, со стабильным FPS и высоким качеством картинки.

## Архитектура

1. **`pc-driver/`** — Нативный C++17 **OpenVR / SteamVR драйвер** (`driver_phonevr.dll`):
   - Реализует `IServerTrackedDeviceProvider`, `ITrackedDeviceServerDriver`, `IVRDisplayComponent` и `IVRVirtualDisplay`.
   - SteamVR определяет телефон как настоящий VR-шлем (`PhoneVR HMD`).
   - Получает IMU-позу и угловую скорость (`vecAngularVelocity`) через Shared Memory (`Local\PhoneVR_SharedIPC_v1`) и передаёт их с `poseTimeOffset` для точного предсказания движения.
   - `WaitForPresent()` жёстко синхронизирован с частотой обновления телефона (90/120 Гц) без скачков и микрофризов.

2. **`pc-streamer/`** — Высокопроизводительный **Rust-сервер** (`phonevr-proto` + `phonevr-server`):
   - Принимает поток IMU с телефона (500–1000 Гц) по UDP (`9944`).
   - Кодирует видеопоток с минимальной задержкой через аппаратный энкодер (`hevc_nvenc` / `h264_nvenc` `-tune ull -zerolatency 1`, `hevc_amf`, `hevc_qsv`).
   - Нарезает кадры на MTU-безопасные UDP-датаграммы (`<= 1360` байт, без IP-фрагментации) с меткой `pose_seq`.
   - Адаптивный битрейт на основе телеметрии декодера телефона (`TimingFeedbackPacket`).

3. **`android-app/`** — **Android VR-клиент** (Kotlin + OpenGL ES 3.0 + `MediaCodec`):
   - `ImuTracker`: опрос `TYPE_GAME_ROTATION_VECTOR` + гироскопа на `SENSOR_DELAY_FASTEST`.
   - `LowLatencyDecoder`: аппаратный `MediaCodec` с `KEY_LOW_LATENCY = 1` и `KEY_PRIORITY = 0`, рендер напрямую в `SurfaceTexture` (zero-copy).
   - `VrRenderer`: VSync-рендер с **Asynchronous Timewarp (ATW)** (доворот кадра по последнему сэмплу гироскопа перед выводом на экран) + шейдер дисторсии линз и коррекции хроматических аберраций.

---

## Сборка и запуск

### 1. Сборка и запуск PC-стримера (Rust)
```powershell
cd pc-streamer
cargo build --release
.\target\release\phonevr-server.exe --hevc --bitrate 60000
```
*(Для аппаратного кодирования требуется `ffmpeg` в `PATH` с поддержкой NVENC / AMF / QSV).*

### 2. Сборка и установка SteamVR-драйвера (C++)
Требуется Visual Studio (MSVC), CMake и [OpenVR SDK](https://github.com/ValveSoftware/openvr):
```powershell
cd pc-driver
cmake -B build -DOPENVR_SDK_DIR="C:\path\to\openvr"
cmake --build build --config Release
cd ..
.\install_driver.ps1
```

### 3. Сборка Android-приложения
Откройте папку `android-app` в **Android Studio** (или соберите через `./gradlew assembleRelease`) и установите APK на телефон.

### 4. Сборка `.ipa` для iPhone (iOS)
Скомпилировать `.ipa` напрямую на Windows нельзя (нужен macOS + Xcode + Apple iOS SDK). Для этого в проекте добавлены:
- Готовый iOS-клиент (`ios-app/PhoneVR/`: SwiftUI + **Metal 120 Гц ProMotion** + **VideoToolbox** HEVC/H.264 + **CoreMotion** 200 Гц + ATW + коррекция дисторсии и хроматических аберраций).
- Конфиг `ios-app/project.yml` для XcodeGen.
- Автоматический workflow `.github/workflows/build-ios-ipa.yml` для **GitHub Actions** (`macos-latest`).

**Как получить `.ipa` без Mac:**
1. Залейте папку `PhoneVR` в приватный или публичный репозиторий на GitHub.
2. Откройте вкладку **Actions** → **Build iOS IPA** → **Run workflow**.
3. Скачайте готовый артефакт `PhoneVR-iOS-IPA` (`PhoneVR.ipa`).
4. Установите `PhoneVR.ipa` на iPhone через **Sideloadly**, **AltStore** или **TrollStore** (если используете Sideloadly/AltStore, подпись выполняется вашим Apple ID).

### 5. Подключение без микрофризов (рекомендуется USB-модем или Wi-Fi 5/6 ГГц)
- **По кабелю (лучший вариант):** включите на телефоне **USB-модем (USB Tethering)** и укажите IP ПК в сети USB-модема (обычно `192.168.42.x`), либо используйте `adb reverse` / `adb forward`.
- **По Wi-Fi:** используйте 5 ГГц или Wi-Fi 6 рядом с роутером, выберите HEVC (H.265) 50–80 Мбит/с и 90/120 Гц.
