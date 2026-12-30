# ASIOBlue

Standalone Windows x64 ASIO 2.3 bridge (`asioblue.dll`) with an out-of-process Win32 configuration utility (`asioblue-setup.exe`) and a lock-free shared-memory PCM contract (`crates/protocol`).

## Workspace Layout

- `crates/protocol` — shared-memory layout constants, kernel object names, registry settings (`HKCU\Software\ASIOBlue\Bridge`), and active WASAPI capture endpoint enumeration.
- `crates/asio-bridge-dll` — COM `IASIO` server (`asioblue.dll`) with optional WASAPI shared-mode input capture (`GetMixFormat` primary path with `stereo f32` fallbacks). Calling `IASIO::controlPanel` spawns `asioblue-setup.exe` without blocking the host UI loop.
- `crates/asio-bridge-setup` — standalone GUI utility (`asioblue-setup.exe`) that displays live consumer status from shared memory, persists settings, and signals `Local\ASIOBlueConfigChanged`.

## Build and Register

Requires Rust (`x86_64-pc-windows-msvc`) and MSVC build tools:

```powershell
cargo build --workspace --release
```

Outputs are written side by side to `target\release\asioblue.dll` and `target\release\asioblue-setup.exe`. Register the COM server from an elevated shell:

```powershell
regsvr32 C:\asio\target\release\asioblue.dll
```

To unregister:

```powershell
regsvr32 /u C:\asio\target\release\asioblue.dll
```

## Shared-Memory Contract

### Kernel Objects and Settings

| Resource | Name | Purpose |
| --- | --- | --- |
| File mapping | `Local\ASIOBlueBridge` | `528,896` bytes (`512`-byte header + `65,984` interleaved stereo `i32` frames at `8` bytes/frame) |
| Data event | `Local\ASIOBlueEvent` | Auto-reset event signaled after prefill, each audio block, and stream stop |
| Config event | `Local\ASIOBlueConfigChanged` | Auto-reset event signaled by `asioblue-setup.exe` when settings change |
| Worker mutex | `Local\ASIOBlueDriverMutex` | Serializes active producer stream ownership |
| Instance lock | `%TEMP%\ASIOBlue.lock` | Exclusive temporary lock file (`DELETE_ON_CLOSE`) |
| Registry key | `HKCU\Software\ASIOBlue\Bridge` | `InputEndpointId` (`REG_SZ`) and `SafetyMs` (`REG_DWORD`) |

### Header Words (`AtomicU64` at byte offset `index * 8`)

| Index | Constant | Direction | Description |
| --- | --- | --- | --- |
| `0` | `W_MAGIC` | Producer -> Consumer | `0x4243_4153_494F_0002` while streaming, `0` otherwise |
| `1` | `W_RATE` | Producer -> Consumer | Active stream sample rate (Hz) |
| `2` | `W_CHANNELS` | Producer -> Consumer | Channel count (`2`) |
| `3` | `W_FORMAT` | Producer -> Consumer | Sample format (`1 = I16`, `2 = I32`, `3 = F32`; producer writes `2`) |
| `4` | `W_GENERATION` | Producer -> Consumer | Monotonic stream generation counter |
| `5` | `W_WRITE_POS` | Producer -> Consumer | Cumulative frames written (ring index: `pos % ring_frames`) |
| `6` | `W_READ_POS` | Consumer -> Producer | Cumulative frames read (reset to `0` at stream start) |
| `7` | `W_DEVICE_RATE` | Consumer -> Producer | Target consumer sample rate (`8_000..=384_000`, defaults to `48_000`) |
| `8` | `W_DEVICE_BITS` | Consumer -> Producer | Consumer bit depth (`16` or `24`) |
| `9` | `W_CORE_READY` | Consumer -> Producer | Non-zero when consumer is ready (displayed by `asioblue-setup.exe`) |
| `10` | `W_QUEUE_DEPTH` | Consumer -> Producer | Consumer queue depth metric |
| `11` | `W_TARGET_SAFETY_MS` | Producer -> Consumer | Ring cushion target in milliseconds (`0..=120`) |

### Stream Lifecycle

1. The consumer opens or creates `Local\ASIOBlueBridge` and publishes `W_DEVICE_RATE`, `W_DEVICE_BITS`, and `W_CORE_READY`.
2. On stream start, the producer checks `sample_rate == W_DEVICE_RATE`, clears `W_MAGIC = 0`, writes `W_RATE`, `W_CHANNELS = 2`, `W_FORMAT = 2`, resets `W_WRITE_POS` and `W_READ_POS`, writes initial silence prefill, updates `W_GENERATION`, stores `W_MAGIC = 0x4243_4153_494F_0002` (`Release`), and signals `Local\ASIOBlueEvent`.
3. Audio frames start at byte offset `512` as interleaved little-endian `i32` stereo pairs (`(pos % ring_frames) * 8`). When `W_MAGIC` becomes `0` or `W_GENERATION` changes, the consumer ends the current session.

## License

MIT
