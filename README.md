# Mem Reduct (Rust port)

A Rust rewrite of [henrypp/memreduct](https://github.com/henrypp/memreduct)
with a modern dark dashboard, GPU monitoring, a process manager and a
RAMMap-style memory list view.

## What's new in v0.3

Everything lives on a single **Overview** dashboard now:

- **CPU / process manager** (System Informer / Process Explorer style)
  - sortable, searchable process table: PID, parent PID, name, CPU %, working
    set, private bytes, threads, handles and priority class
  - per-process CPU is sampled every second and normalised by core count, plus
    a per-core load strip (PerfWindow style) and a CPU history sparkline
  - a resizable **Full view** window for the whole process list
  - actions: End process (with confirmation), Suspend, Resume, set priority
    class, processor affinity, per-process working-set trim and a PowerShell
    details dialog
  - **Efficiency mode / Low I/O priority** with a preview dialog that shows the
    exact before → after values before anything is applied; Restore reverts them
  - **Exclude** keeps a process out of future working-set trims (WinMemClean
    style)
- **RAMMap-style panel**
  - live page counts / sizes for zeroed, free, standby, modified, modified
    no-write, modified pagefile and bad pages, plus standby priorities 0-7,
    each with a plain-language hover tooltip
  - one-click **Purge standby list** and **Purge low-priority standby**, plus
    empty working sets, flush modified list, flush system file cache and
    flush volume cache
  - **Smart clean** only purges the areas that are actually large, avoiding
    needless freezes
  - the same Native API calls as the memory cleaner are used, so purges run
    through the background worker and never freeze the UI
- **One-click "Clean cache + memory"** from the header or RAMMap panel, plus
  auto-purge of cold standby pages when they exceed a configurable size
- **Stat cards with tooltips**, battery card when present, and an uptime /
  poll-status footer (PerfWindow style). Cards for missing hardware are hidden.

v0.2 is still included: non-blocking background workers, the full dark egui
theme, history graphs and NVIDIA GPU monitoring (`nvidia-smi` plus per-process
counters).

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

The GUI **runs as administrator by default**: if launched unelevated it silently
relaunches itself through UAC (only Windows' own prompt appears, no in-app
dialog). Monitoring commands work without elevation, but purges need it.

## Requirements

- Windows 7 SP1 or newer, 64-bit (efficiency mode needs Windows 10 1809+)
- Rust with MSVC toolchain
- NVIDIA driver with `nvidia-smi` for GPU stats (the app still works without it)

## Build

```bat
cargo build --release
:: or
build.bat
```

Output: `target\release\memreduct.exe` (also copied to `bin\` by `build.bat`).

## Usage

```text
memreduct                    Launch the dashboard (admin required)
memreduct status             Print memory and GPU stats
memreduct clean              Clean default regions
memreduct clean --full       Clean every region
memreduct clean --mask FF    Clean a custom mask
memreduct monitor            CLI monitor with auto-clean
memreduct processes --top 20 Top processes by CPU usage
memreduct rammap             Memory list breakdown (RAMMap style)
memreduct purge standby      Purge one list: working, modified, standby,
                             low, cache, volume, all
memreduct help               Help
```

The original `-clean` and `-clean:full` switches are also accepted.

## License

GPL-3.0-only, matching the original project.
