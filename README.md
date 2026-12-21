# Xenon

**Xenon** is a remote play engine for Windows. It captures a single
application window or a whole monitor, encodes it with the GPU, and streams it over an encrypted
connection to a paired device on the local network, while relaying the
device's touch and keyboard input back to the application.

It relies only on components already present in Windows. Nothing else needs
to be installed.

---

## Highlights

- **Window or monitor capture**: Windows.Graphics.Capture. Window targets are
  cropped on the GPU to the client area. No title bar, borders, cursor or capture
  outline. A window upscaled by Magpie can be streamed as Magpie's picture.
- **Static screens**: after a keyframe the last frame is encoded a few more
  times, so encoders and decoders that hold one frame still show a still picture.
- **Hardware encoding**: H.264 through Media Foundation, using NVENC, AMF or
  Quick Sync when available, with the Windows software encoder as fallback.
  Low-latency CBR, on-demand keyframes, idle when the picture is static.
- **Audio**: WASAPI loopback of the system mix, streamed as PCM.
- **Input**: taps, drags, scrolling, keys and key combos from an allow-list, mapped onto the
  target window or monitor via `SendInput` (or `PostMessage` for windows). Clicks and key
  taps are paced so games that read input once per frame register them.
- **Secure by default**: TLS 1.3, PIN pairing, certificate pinning and
  local-network-only access, with no option to weaken them.
- **Process isolation**: the engine runs in its own process controlled over
  private stdio pipes, so a driver or capture fault cannot take down the
  controlling application.
- **Discovery**: clients locate engines on the LAN with a UDP broadcast.

## Architecture

```
┌────────────┐  JSON over stdio  ┌────────────┐  TLS 1.3  ┌────────┐
│ Controller │ ────────────────► │ xenon-host │ ────────► │ Client │
└────────────┘                   └────────────┘           └────────┘
```

| Component | Role |
|---|---|
| `xenon-core` | The engine: capture, encoding, audio, input, networking and pairing, behind a JSON command API. |
| `xenon-host` | The executable. Runs the engine and serves its command API over stdio. |
| Client | Any device that speaks the Xenon wire protocol. A reference client is included in Rust. |

## Security model

| Threat | Mitigation |
|---|---|
| Remote network access | Connections and discovery from non-local addresses are dropped before parsing. |
| Eavesdropping | All traffic after the TCP handshake is TLS 1.3 with mutual authentication. |
| Unauthorised devices | Only devices paired by certificate fingerprint can stream or send input. |
| PIN guessing | SPAKE2 pairing prevents offline attacks. Five failures close the window, and PINs are single-use and expire. |
| Man in the middle | Pairing is bound to both certificates, and paired devices pin the engine certificate. |
| Key theft | The engine's private key is sealed with DPAPI for the current Windows user. |
| Local control | The control channel is the process's inherited pipes. No port or named pipe is exposed. |
| Resource exhaustion | Client messages are capped at 4 KiB, concurrent handshakes are limited, every stage has a timeout and discovery replies are rate-limited. |
| Hostile input | System keys (Windows, Alt, Menu, Print Screen) are blocked unless the host app enables `allowSystemKeys`, and pointer input is clamped to the target window or monitor. |

## Getting started

### Requirements

- Windows 10 version 1903 or later
- Rust 1.88+ with the MSVC or MinGW toolchain

### Build

```powershell
cargo build --release
```

### Test

```powershell
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
```

The ignored live tests open windows and use the real GPU pipeline. The Magpie test needs
Python (`py`) and a Magpie.Core build such as pixelift, and it covers the screen while it runs:

```powershell
cargo test -p xenon-core --test live_capture -- --ignored
cargo test -p xenon-core --test magpie_live static_window_keyframe_arrives_live -- --ignored
$env:XENON_PIXELIFT = "C:\path\to\pixelift.dll"; cargo test -p xenon-core --test magpie_live streams_and_taps_through_magpie_live -- --ignored
```

## Usage

Start `xenon-host` with a per-user state directory and send JSON commands, one
per line:

```powershell
xenon-host.exe --state-dir "$env:LOCALAPPDATA\Xenon"
```

```json
{"id":1,"cmd":"start","hwnd":1312,"config":{"fps":60}}
{"id":2,"cmd":"startPairing","ttlSecs":120}
{"id":3,"cmd":"listDevices"}
```

Each command receives a reply carrying the same `id`. State changes arrive as
`{"event":"state","info":{...}}`.

## Repository layout

```
crates/
  xenon-core/     engine library
    src/win/      Windows capture, encoder, audio and input backends
    tests/        end-to-end tests over TLS with a simulated backend
  xenon-host/     executable
```

## Status

Xenon is in active development, and the command API may change between
releases.

### Limitations

- Exclusive-fullscreen applications cannot be captured.
- Scaling and NV12 conversion run on the GPU's video processor. Adapters without one fall back to CPU conversion at native resolution.
- Audio is captured from the full system mix rather than a single application.
- H.264 only, with one viewer per session.

## License

Xenon is licensed under the [GNU General Public License v3.0](https://www.gnu.org/licenses/gpl-3.0.html).
