# FrameLab · Phase 3

Shadow Mode is the default validation step before any physical prefetch work.
All five modes process metadata only. The Rust application never opens the
asset paths named in a trace. Journals and reports **do** write to disk.

## Windows x64

Run FrameLab.exe directly or run FrameLab-Setup.exe for a per-user install
with a Start menu shortcut and uninstaller. The executable opens the dashboard
in the default browser and serves it on IPv4 loopback. Keep the console open.
Import a JSONL file, an English UTF-8 Process Monitor CSV with Time of Day
and process name, or a saved JSON report. Use examples/route.jsonl for a
synthetic smoke test. Reports and journals are retained under
%LOCALAPPDATA%\.framelab (Linux uses ~/.framelab, cloud env.sh uses target/.framelab). Journals may contain
sensitive file paths. Delete them manually when no longer needed.

For live Windows capture, run from a terminal with permission to start an
ETW session. Replace 1234 with the target PID and begin before loading the
level. Stop capture with Ctrl+C, then close the console after review.

    .\FrameLab.exe capture "Game" "Level one" 1234

The built-in Microsoft-Windows-Kernel-File consumer tracks opens and read
requests by PID. Pre-existing handles, unresolved names, late events, ETW
loss and memory-mapped I/O can reduce visibility. Stop before PID reuse.
The capture writes a reusable .trace.jsonl file. ETW buffering can make
predictions too late. Capture alone supplies no frames. For frame correlation,
feed an ordered stream from a producer combining reads and frame end events,
or replay a merged trace. A read may be serviced by the OS cache. A spike
with a read is temporal correlation only, never proof of a disk stall.

## Command line

    framelab live GAME SCENARIO [MODE]
    framelab replay GAME SCENARIO FILE [MODE] [PROCESS.EXE]
    framelab capture GAME SCENARIO PID [MODE]

Live accepts newline-delimited UTF-8 JSON on standard input. Use Unix
microseconds in live mode and monotonically ordered microseconds on a common
clock for replay. File identities are case sensitive. Offsets and sizes are
bytes. Frame timestamps mark frame end. Use consecutive, nonoverlapping frames.

    {"us":1000,"file":"pack.bin","offset":0,"size":4096}
    {"us":40000,"frame_us":40000,"arm":"disabled"}

* learning records access patterns and a replayable trace.
* shadow evaluates six online models and simulates hybrid cache admission.
* assisted simulates admission at a 90% exponentially weighted hit score.
* adaptive adjusts simulated admission using recent hybrid errors.
* benchmark summarizes externally measured enabled and disabled frame
  samples labeled with arm. Only controlled, matched A/B runs can establish
  performance changes. FrameLab never enables caching itself.

Each run starts cold for its game and scenario. Models forecast the next
exact (file, offset, size) tuple. Sequential advances one read length,
frequency selects the most common region, recency repeats the last,
first-order Markov uses the most common successor and time series
extrapolates velocity over three samples. Hybrid votes by recent accuracy.
Scoring precedes training. Live issuance is timed after flushing the forecast.
Replay uses the trigger time and assumes zero computation and transfer delay.
Equal-time or earlier requests cannot score. The last prediction stays
pending. Recall includes the cold first read. Rankings use F1. A frame of at
least 33 ms with observed reads in the frame (up to 10 seconds of lookback)
counts once. Processing time includes engine logging, excluding ingestion,
report generation and rendering.

Simulated FIFO and LRU caches retain exact regions across requests. Distinct
overlapping ranges are counted separately. Volumes per algorithm count
resolved predictions, while cache loaded bytes exclude resident duplicates.
The recommendation is the smallest capacity attaining at least 95% of the
best measured coverage, breaking ties by coverage. No recommendation is
issued without hits. Memory figures describe hypothetical asset bytes.
Actual metadata, model tables, journal storage and lead samples can grow
with trace length. Review history across runs before choosing a budget.

## Cloud development

From /workspace/FrameLab run bash setup.sh, then source env.sh for the
isolated Rust and MinGW tools. Run cargo test --locked and cargo build
--release --locked. Start target/release/framelab for the dashboard or run
target/release/framelab replay Test Route examples/route.jsonl for JSON.
Run bash package.sh for the Windows x64 executable, NSIS installer and
SHA-256 checksums in dist. The Linux build cannot validate Windows ETW or
installation. Windows artifacts are unsigned.
