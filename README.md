# FrameLab

**Can a game’s next asset read be predicted early enough to help?** FrameLab records file requests and frame timing on Windows, compares six prediction algorithms, and estimates how much memory their predictions would need. Start in **Shadow Mode** to study a workload without preloading assets.

[**Download portable EXE**](https://github.com/s3nafps/FrameLab/releases/download/v0.2.0/FrameLab.exe) · [**Download installer**](https://github.com/s3nafps/FrameLab/releases/download/v0.2.0/FrameLab-Setup.exe) · [Release notes](https://github.com/s3nafps/FrameLab/releases/tag/v0.2.0) · [SHA-256 checksums](https://github.com/s3nafps/FrameLab/releases/download/v0.2.0/SHA256SUMS)

Windows x64 · Rust · v0.2.0 experimental build · Unsigned

![Shadow Mode dashboard showing prediction recall over time and simulated coverage at six cache sizes](docs/dashboard.png)

*This example uses synthetic sequential and random reads. The recommended budget applies only to that trace. Simulated coverage does not establish an FPS or stutter improvement.*

## Choose a download

| File | When to use it |
| --- | --- |
| [FrameLab.exe](https://github.com/s3nafps/FrameLab/releases/download/v0.2.0/FrameLab.exe) | Run the native Windows app directly. No installation needed. |
| [FrameLab-Setup.exe](https://github.com/s3nafps/FrameLab/releases/download/v0.2.0/FrameLab-Setup.exe) | Install for your Windows account with a Start menu shortcut and uninstaller. |
| [Sample trace](https://github.com/s3nafps/FrameLab/releases/download/v0.2.0/route.jsonl) | Explore the dashboard without a game or live tracing privileges. |

Both executables are unsigned. Windows may display a warning. Verify the download before running it.

<details>
<summary>Check a download with PowerShell</summary>

Open PowerShell in your download folder. Run the command for the file you chose and compare the full hash with [SHA256SUMS](https://github.com/s3nafps/FrameLab/releases/download/v0.2.0/SHA256SUMS).

```powershell
Get-FileHash .\FrameLab.exe -Algorithm SHA256
Get-FileHash .\FrameLab-Setup.exe -Algorithm SHA256
```

A matching hash verifies that the file matches the published build. It does not verify the publisher’s identity.
</details>

## Try Shadow Mode in one minute

1. Download the portable app and the sample trace above.
2. Open FrameLab and select **Trace dashboard**. Keep the console open while the local viewer runs.
3. Enter **Demo** as the game and **Route** as the scenario. Leave **Shadow** selected.
4. Choose `route.jsonl` and select **Analyze trace**.

Expect **5 reads** and **1 storage-correlated stutter**. Sequential prediction gets three next reads right, misses the jump back to the beginning, and leaves its last prediction pending. The sample contains only metadata. No game files are required.

## Capture a live session

> [!WARNING]
> Use only offline games that explicitly permit monitoring and asset reads. Avoid protected titles and online matches. FrameLab uses Windows tracing without game injection, memory modification or drivers. Anti-cheat compatibility is unverified.

1. Launch the game, then open FrameLab or click **Refresh**. Check the executable and PID. Detection ranks likely game windows using installation paths and executable names.
2. Name a repeatable scenario, such as a walk from a checkpoint to a town gate. Select **Shadow** and click **Start session** before loading the level.
3. Follow the route and click **Stop**. Open the saved JSON report in **Trace dashboard** to review charts and compare runs.

FrameLab saves reports, traces and prediction journals under `%LOCALAPPDATA%\.framelab`. Portable builds also write here. Review paths for private information before sharing logs.

<details>
<summary>View the native Windows session controls</summary>

![FrameLab native window with game selection, scenario, mode, consent controls and session output](docs/windows.png)

*Windows executable shown under Wine.*
</details>

## Pick a mode

| Mode | What it does | Extra asset reads |
| --- | --- | --- |
| **Shadow** · default | Scores forecasts against later requests and simulates cache budgets | None |
| Learning | Records a trace for later replay | None |
| Assisted | Reads predicted regions when the recent hybrid hit score reaches 90% | Opt-in |
| Adaptive | Adjusts read size with confidence and pauses new submissions for 500 ms after a slow frame | Opt-in |
| Benchmark | Alternates FrameLab prefetch off, on, on, off for 30 seconds each | Opt-in during enabled periods |

Only the native session window can start physical prefetching. Choose a narrow local asset folder and confirm each session. Trace imports and command-line replay never preload assets. The worker caps each read at 256 KiB and sustained payload at 16 MiB/s. Additional I/O can hurt performance.

## Read the results

- **Prediction quality** ranks sequential, frequency, recency, Markov, time-series and hybrid models by F1. Precision measures how often forecasts were right. Recall measures how many real reads were predicted. Lead time shows how early the correct forecasts arrived.
- **Cache coverage** compares FIFO and LRU from 128 MiB to 4 GiB. FrameLab recommends the smallest size reaching 95% of the best simulated coverage. It does not reserve that memory.
- **Frame timing** associates file reads with DXGI submission intervals of at least 33 ms. A read in a slow frame does not prove a disk stall. The OS may already have cached the data.
- **Benchmark results** include median and p99 intervals, spike counts and prefetch bytes. Repeat the same route under matched conditions. Windows can retain cached data between periods. Only controlled trials can establish a benefit.

## Troubleshooting and development

| Symptom | What to check |
| --- | --- |
| No reads appear | Verify the PID and start before files open. Memory-mapped I/O and existing handles can be missed. |
| Windows denies tracing access | Check [ETW permissions](WINDOWS.md) or import an existing trace. Keep security controls enabled. |
| No frame samples | The capture expects DXGI Present events. Other graphics paths may produce no usable samples. |
| No physical reads | Check the selected folder, supported file types, confidence score and rejection counters. |

[CLI, trace format and build instructions](docs/REFERENCE.md) · [Windows design, sources and validation checklist](WINDOWS.md) · [All releases](https://github.com/s3nafps/FrameLab/releases)

Build from source with Rust 1.88 and Cargo. On Windows, running without arguments opens the native session window.

```sh
cargo test --locked
cargo run --release --locked
```

The native window and replay have been exercised under Wine. Real Windows ETW capture, installer behavior and controlled game benchmarks still require validation.
