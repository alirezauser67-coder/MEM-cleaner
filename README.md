# Mem Reduct (Rust port)

A Rust rewrite of [henrypp/memreduct](https://github.com/henrypp/memreduct)
with a modern dark dashboard and GPU monitoring (inspired by `script.py`).

## What's new in v0.2

- **No more "Not Responding"** — memory cleaning, GPU polling and process
  details all run on background threads. The UI keeps painting and responding
  the whole time.
- **Full dark UI** built with `egui`, using the palette from `script.py`:
  header with live badge, six stat cards, mini stats, history sparklines and
  two side-by-side panels.
- **GPU monitor**:
  - `nvidia-smi` queries VRAM, load, temperature, power, fan and clocks
  - per-process VRAM / GPU usage from Windows performance counters
  - search, sortable columns, status badges, End Process and Details
  - pause / refresh controls and history graphs
- **Memory cleaner**: one-click clean, full clean, auto-clean by threshold
  and/or interval, editable warning/danger levels and tray behaviour.
- **System tray** icon with colour-coded memory level; left-click cleans,
  right-click opens a menu.

## Original behaviour preserved

The same Native API calls, mask bits, cleaning order and Windows version gates
as the C application:

- `MemoryEmptyWorkingSets`, `MemoryFlushModifiedList`,
  `MemoryPurgeStandbyList`, `MemoryPurgeLowPriorityStandbyList`
- `SystemFileCacheInformationEx` (limits set to `MAXSIZE_T`)
- `SystemRegistryReconciliationInformation` (Windows 8.1+)
- `SystemCombinePhysicalMemoryInformation` (Windows 10+)
- volume cache flushing for the modified file cache
- the same INI keys and file locations (portable or `%APPDATA%`)

The GUI **requires administrator privileges**. When launched without them it
shows an error and offers to restart through UAC.

## Requirements

- Windows 7 SP1 or newer, 64-bit
- Rust with MSVC toolchain
- NVIDIA driver with `nvidia-smi` for GPU stats (the app still works without it)
- For crates.io downloads, `.cargo/config.toml` points cargo at the local
  proxy `http://127.0.0.1:10808`. Dependencies are already vendored in the
  cargo cache; remove/edit that file if you use a different proxy.

## Build

```bat
cargo build --release
:: or
build.bat
```

Output: `target\release\memreduct.exe` (also copied to `bin\` by `build.bat`).

## Usage

```text
memreduct                  Launch the dashboard (admin required)
memreduct status           Print memory and GPU stats
memreduct clean            Clean default regions
memreduct clean --full     Clean every region
memreduct clean --mask FF  Clean a custom mask
memreduct monitor          CLI monitor with auto-clean
memreduct help             Help
```

The original `-clean` and `-clean:full` switches are also accepted.

## License

GPL-3.0-only, matching the original project.
