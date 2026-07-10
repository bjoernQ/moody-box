# Cutebot

Voice-reactive robot eyes for the **ESP32-S3-BOX-3**, built with [esp-hal](https://github.com/esp-rs/esp-hal) and Rust `no_std`.

Hold the **BOOT** button to record what you say. When you release, the recording is sent to the **Google Gemini API**, which transcribes your speech and picks an emotional reaction. The on-screen robot eyes change mood and color, and a matching sound plays through the speaker.

The project is structured so you can reuse individual pieces — the eye renderer, SPI DMA display driver, audio pipeline, or Gemini client — in your own embedded projects.

## Demo flow

```mermaid
sequenceDiagram
    participant User
    participant BootBtn as BOOT button
    participant I2S as Audio task
    participant Gemini as Gemini task
    participant UI as Display core
    participant Speaker

    User->>BootBtn: Press and hold
    BootBtn->>I2S: Record PCM → WAV buffer
    I2S->>UI: Recording progress bar
    User->>BootBtn: Release
    I2S->>Gemini: WAV via RECORDED_DATA signal
    Gemini->>UI: State = WaitingForAnswer
    Gemini->>Gemini: TLS POST + base64 audio
    Gemini->>UI: Emotion signal
    Gemini->>Speaker: SoundFx signal
    UI->>UI: RoboEyes mood + scanline FX
```

## Hardware

| Component | Details |
|-----------|---------|
| Board | [ESP32-S3-BOX-3](https://github.com/espressif/esp-box) |
| Display | 2.4" ILI9341, 320×240, SPI |
| Audio in | ES7210 ADC (microphones) |
| Audio out | ES8311 DAC + speaker |
| Button | BOOT (GPIO0), active low |
| Network | On-board Wi-Fi |

Pin mappings for I2S and I2C are defined in [`src/audio.rs`](src/audio.rs) and [`src/ui.rs`](src/ui.rs). The BOX-3 uses slightly different I2S data pins than the original BOX; this project targets the BOX-3 wiring (see comments in the audio module if you need to adapt).

## Architecture

The firmware runs **two CPU cores**:

| Core | Responsibility |
|------|----------------|
| **PRO CPU** | Embassy async runtime: Wi-Fi, TCP/TLS, Gemini API, I2S DMA |
| **APP CPU** | Tight display loop: frame buffer, RoboEyes animation, SPI flush |

Tasks on the PRO CPU communicate with the display core through lock-free [`embassy_sync::Signal`](https://docs.embassy.dev/embassy-sync) channels defined in [`src/app.rs`](src/app.rs):

```
┌─────────────────────────────────────────────────────────────┐
│  PRO CPU (Embassy)                                          │
│  ┌──────────┐  ┌──────────┐  ┌──────────┐  ┌─────────────┐  │
│  │ Wi-Fi /  │  │  I2S RX  │  │  I2S TX  │  │   Gemini    │  │
│  │   net    │  │ record   │  │ playback │  │  TLS client │  │
│  └────┬─────┘  └────┬─────┘  └────▲─────┘  └─────┬───────┘  │
│       │             │             │              │          │
│       │      app.rs channels (Signal / Atomic)   │          │
└───────┼─────────────┼─────────────┼──────────────┼──────────┘
        │             │             │              │
┌───────┼─────────────┼─────────────┼──────────────┼────────┐
│  APP CPU            │             │              │        │
│                     ▼             │              ▼        │
│            ┌──────────────────────────────────────────┐   │
│            │  ui.rs — RoboEyes + SPI DMA → ILI9341    │   │
│            └──────────────────────────────────────────┘   │
└───────────────────────────────────────────────────────────┘
```

### Crate layout

| Module | File | Reuse |
|--------|------|-------|
| [`app`](src/app.rs) | Shared enums, atomics, inter-task signals | Copy the pattern for decoupling tasks |
| [`roboeyes`](src/roboeyes.rs) | Animated eyes for `embedded-graphics` | **Standalone** — any RGB565 display |
| [`spi_dma_displayinterface`](src/spi_dma_displayinterface.rs) | DMA SPI for `mipidsi` | **Standalone** — any esp-hal SPI+DC display |
| [`gemini`](src/gemini.rs) | TLS REST client, base64 WAV upload | Adapt for other Gemini prompts/models |
| [`audio`](src/audio.rs) | ES7210/ES8311 + I2S record/playback | Adapt GPIO/pins for your board |
| [`ui`](src/ui.rs) | Full display loop for this demo | Reference implementation |
| [`net`](src/net.rs) | Wi-Fi reconnect loop | Generic esp-radio + Embassy pattern |

## Prerequisites

1. **Rust ESP toolchain** — install via [espup](https://github.com/esp-rs/espup):
   ```bash
   espup install
   espup sync
   ```
2. **espflash** — for flashing and monitoring:
   ```bash
   cargo install espflash
   ```
3. **Google Gemini API key** — create one at [Google AI Studio](https://aistudio.google.com/apikey).
4. A Wi-Fi network the board can join.

## Configuration

Credentials are baked in at **compile time** via `env!()` macros. Set them in [`.cargo/config.toml`](.cargo/config.toml) under `[env]`:

```toml
[env]
SSID = "your-wifi-ssid"
PASSWORD = "your-wifi-password"
GEMINI_API_KEY = "your-gemini-api-key"
```

Alternatively, export them in your shell before building:

```bash
export SSID="my-network"
export PASSWORD="secret"
export GEMINI_API_KEY="AIza..."
cargo build --release
```

Do **not** commit real credentials. Keep `.cargo/config.toml` with placeholders only, or use local overrides that stay out of git.

## Build and flash

```bash
cargo build --release
cargo run --release
```

`cargo run` uses the runner defined in `.cargo/config.toml` (`espflash flash --monitor`).

On boot the display shows a **console log**, then switches to the robot-eyes view so you can verify Wi-Fi and IP assignment in the serial output.

## Usage

1. Flash the firmware and wait for `Got IP: …` in the monitor.
2. The eyes animate idle blinks and random gaze by default.
3. **Press and hold BOOT** to record (progress bar at the bottom).
4. **Release** to stop — display will show `> Waiting...` while Gemini processes the audio.
5. The eyes adopt the detected mood (happy / sad / angry / neutral) and a sound plays.
6. After ~5 seconds the eyes return to the default neutral look.

## Implementation details

### Display pipeline

1. A full-frame RGB565 buffer lives in PSRAM (`320 × 240` pixels).
2. [`RoboEyes`](src/roboeyes.rs) draws into an [`embedded-graphics-framebuf`](https://crates.io/crates/embedded-graphics-framebuf) each iteration.
3. Optional CRT-style scanline dimming and horizontal glitch bands add character ([`scanline_effects`](src/ui.rs)).
4. The frame is pushed to the panel through [`SPIInterface`](src/spi_dma_displayinterface.rs).

The display task **never awaits** — it runs on the second core so animation stays smooth while TLS and DNS run on the async executor.

### Audio pipeline

- **Sample rate:** 16 kHz, 16-bit, stereo PCM.
- **Recording:** I2S RX DMA fills chunks; while BOOT is held, samples append to a ~500 KiB Vec with a WAV header written in [`write_wav_header`](src/audio.rs).
- **Debounce:** Recording continues for 500 ms after button release to avoid chopping trailing phonemes.
- **Playback:** Raw PCM clips in [`assets/`](assets/) are streamed through I2S TX DMA when [`SOUND_FX_CHANNEL`](src/app.rs) fires.

Sound files are PCM without headers (`*.raw`). Generate them from WAV with the tool of your choice.

### Gemini integration

[`gemini::generate_content`](src/gemini.rs) opens a **TLS 1.2** connection using [`embedded-tls`](https://crates.io/crates/embedded-tls). The WAV file is **base64-encoded inline** in the JSON body. Base64 encoding yields periodically so the I2S task is not starved.

The prompt asks Gemini to transcribe the audio and respond with one of: `happy`, `sad`, `neutral`, `angry`. [`parse_emotion`](src/gemini.rs) scans the streamed HTTP response for those keywords (case-insensitive).

Default model: `gemini-3.1-flash-lite-preview`. Change the URL in `gemini.rs` to use another model.

## Security and privacy

This is a hobby demo, not hardened production firmware. Be aware of:

- **Compile-time secrets** — Wi-Fi password and Gemini API key are embedded in the flash binary. Anyone with physical access to the device could extract them. Use a dedicated API key with usage limits, and a guest Wi-Fi network if possible.
- **TLS certificate verification disabled** — the Gemini client uses [`embedded_tls::NoVerify`](src/gemini.rs) because full CA verification is heavy on embedded targets. Traffic is still encrypted, but not authenticated against a trusted root store.
- **Voice data leaves the device** — recordings are sent to Google's Gemini API for transcription and emotion classification. Do not use this demo where that is unacceptable.

## Third-party components

| Component | Source | License |
|-----------|--------|---------|
| RoboEyes eye animation | [FluxGarage/RoboEyes](https://github.com/FluxGarage/RoboEyes) (Rust port in [`src/roboeyes.rs`](src/roboeyes.rs)) | GPL-3.0 |

## License

Copyright © 2026 bjoernQ

This project is free software licensed under the [GNU General Public License v3.0 or later](LICENSE).

The RoboEyes port is derived from FluxGarage RoboEyes (© Dennis Hoelscher, GPL-3.0). See [`src/roboeyes.rs`](src/roboeyes.rs) for attribution.
