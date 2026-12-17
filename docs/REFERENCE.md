# FrameLab reference

## Physical reads and measurement

Assisted submits the next hybrid prediction at a recent hit score of 90%
or higher. Adaptive varies its cap from 64 to 128 to 256 KiB at scores of
70%, 80% and 90%. It stops submitting new requests for 500 ms after a DXGI
interval of at least 33 ms. In-flight I/O can still finish. The worker
uses a queue of eight jobs, limits attempts to 64/s sustained and reads
at most 256 KiB per job (16 MiB/s maximum sustained payload). It checks
the approved directory, path components, resolved handle, extension and
file bounds. Supported extensions are pak, ucas, utoc, vpk, bsa, ba2,
bundle, assets, archive, rpf, dds, mesh, bank, pck, wad and big.
Use a trusted, stable directory on a fixed disk without junctions or links.

Benchmark runs four 30-second periods with FrameLab prefetch off, on, on,
off. It uses Assisted gating, drains the worker at boundaries and excludes
the first two seconds of frame samples in each period. Repeat the same
route each time. Compare sample counts, median, p99 and spikes. Results
without frames or enabled reads are inconclusive. Windows manages its own
cache throughout. File reads may hit RAM, earlier periods can warm later
periods and extra traffic can worsen performance. Repeat controlled trials
with consistent settings, warm-up and workload before drawing conclusions.

File capture only maps opens observed during the session. Pre-existing
handles, unresolved names, memory mapping, delayed records and ETW loss
can limit coverage. DXGI timing uses submission starts on one swap chain.
It cannot establish display latency or support every graphics API.
See [Windows design and validation](../WINDOWS.md).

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
* assisted and adaptive simulate their respective gates on CLI input.
* benchmark summarizes externally measured enabled and disabled frame
  samples labeled with arm. Use the native window for timed trials.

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
