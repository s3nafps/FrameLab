//! Native sessions alone can create a worker. Uploaded traces never reach this code.
use crate::{
    engine::{Event, Mode},
    prefetch::Worker,
};
use std::{io, path::PathBuf};

const PERIOD: u64 = 30_000_000;
const SETTLE: u64 = 2_000_000;
const ENABLED: [bool; 4] = [false, true, true, false];

fn authorized(mode: Mode, root: Option<PathBuf>) -> io::Result<Option<Worker>> {
    match (mode, root) {
        (Mode::Shadow | Mode::Learning, None) => Ok(None),
        (Mode::Assisted | Mode::Adaptive | Mode::Benchmark, Some(dir)) => {
            Worker::new(dir).map(Some)
        }
        _ => Err(io::Error::other(
            "Physical reads require explicit per-session consent and an asset directory",
        )),
    }
}

#[derive(Default)]
struct Schedule {
    phase: usize,
    since: u64,
    frames: [u64; 4],
    bytes: [u64; 4],
    baseline: u64,
}
impl Schedule {
    fn advance(&mut self, t: u64, worker: &Worker) {
        if self.phase >= 4 || t.saturating_sub(self.since) < PERIOD {
            return;
        }
        worker.pause();
        let bytes = worker.stats()["bytes"].as_u64().unwrap_or_default();
        self.bytes[self.phase] = bytes - self.baseline;
        self.baseline = bytes;
        self.phase += 1;
        self.since = t;
        if self.phase < 4 && ENABLED[self.phase] {
            worker.resume()
        }
    }
    // Reject frames spanning a switch or delivered late from an earlier phase.
    fn label(&mut self, e: &mut Event) -> bool {
        if self.phase >= 4 {
            return false;
        }
        match e {
            Event::Frame { us, frame_us, arm } => {
                if us.saturating_sub(*frame_us) < self.since + SETTLE {
                    return false;
                }
                *arm = Some(
                    if ENABLED[self.phase] {
                        "enabled"
                    } else {
                        "disabled"
                    }
                    .into(),
                );
                self.frames[self.phase] += 1;
                true
            }
            Event::Read { us, .. } => *us >= self.since,
        }
    }
    fn outcome(&self) -> &'static str {
        if self.phase != 4 {
            "Incomplete • capture ended early"
        } else if self.frames.contains(&0) {
            "Inconclusive • missing DXGI intervals"
        } else if self.bytes[1] == 0 || self.bytes[2] == 0 {
            "Inconclusive • missing physical reads in enabled periods"
        } else {
            "Complete • verify workload consistency and cache carryover"
        }
    }
}

#[cfg(windows)]
pub fn session(
    pid: u32,
    game: String,
    scenario: String,
    mode: Mode,
    root: Option<PathBuf>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    output: crate::Snapshot,
) -> crate::Result<()> {
    use crate::{
        capture,
        engine::{now, Engine},
        session_path,
    };
    use serde_json::json;
    use std::{
        fs::File,
        io::{BufWriter, Write},
        sync::atomic::Ordering,
        time::Instant,
    };
    let worker = authorized(mode, root)?;
    let benchmark = mode == Mode::Benchmark;
    let path = session_path()?;
    let mut raw = BufWriter::new(File::create_new(path.with_extension("trace.jsonl"))?);
    let mut log = BufWriter::new(File::create_new(path.with_extension("jsonl"))?);
    writeln!(
        log,
        "{}",
        json!({"game":game,"scenario":scenario,"pid":pid,"mode":mode,"live":true})
    )?;
    let mut engine = Engine::new(log, mode, true);
    let mut schedule = Schedule::default();
    if benchmark {
        worker.as_ref().unwrap().pause()
    }
    let mut refresh = Instant::now();
    let snapshot = |engine: &Engine<BufWriter<File>>, schedule: &Schedule, status: &str| {
        let mut r = engine.report();
        r["status"] = json!(status);
        r["game"] = json!(game);
        r["scenario"] = json!(scenario);
        r["live"] = json!(true);
        r["physical"] = json!(worker.as_ref().map(Worker::stats));
        if benchmark {
            r["periods"] =
                json!({"enabled":ENABLED,"frames":schedule.frames,"bytes":schedule.bytes});
        }
        r
    };
    let mut started = false;
    *output.lock().unwrap() = snapshot(&engine, &schedule, "Starting ETW");
    capture::stream(pid, stop.clone(), |event| {
        let t = now();
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if benchmark {
            // Exclude ETW startup from the first timed period.
            if !started {
                schedule.since = t;
                started = true;
            }
            schedule.advance(t, worker.as_ref().unwrap());
            if schedule.phase == 4 {
                stop.store(true, Ordering::Release);
                return Ok(());
            }
        }
        if let Some(mut event) = event {
            if !benchmark || schedule.label(&mut event) {
                serde_json::to_writer(&mut raw, &event)?;
                writeln!(raw)?;
                let read = matches!(event, Event::Read { .. });
                engine.observe(event)?;
                if read && (!benchmark || ENABLED[schedule.phase]) {
                    if let (Some(w), Some((file, offset, size))) = (&worker, engine.candidate()) {
                        w.submit(file, offset, size);
                    }
                }
            }
        }
        if refresh.elapsed().as_millis() >= 500 {
            let status = if benchmark {
                format!(
                    "Period {}/4 • {} • {} s remaining",
                    schedule.phase + 1,
                    if ENABLED[schedule.phase] { "ON" } else { "OFF" },
                    30 - t.saturating_sub(schedule.since) / 1_000_000
                )
            } else {
                "Observing".into()
            };
            *output.lock().unwrap() = snapshot(&engine, &schedule, &status);
            refresh = Instant::now();
        }
        Ok(())
    })?;
    if let Some(w) = &worker {
        w.pause()
    }
    raw.flush()?;
    engine.finish()?;
    let r = snapshot(
        &engine,
        &schedule,
        if benchmark {
            schedule.outcome()
        } else {
            "Complete"
        },
    );
    std::fs::write(path.with_extension("json"), serde_json::to_vec(&r)?)?;
    *output.lock().unwrap() = r;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{now, Engine};
    #[test]
    fn consent_and_live_gates() {
        for mode in [Mode::Shadow, Mode::Learning] {
            assert!(authorized(mode, None).unwrap().is_none());
            assert!(authorized(mode, Some(".".into())).is_err());
        }
        for mode in [Mode::Assisted, Mode::Adaptive, Mode::Benchmark] {
            assert!(authorized(mode, None).is_err());
        }
        for mode in [
            Mode::Shadow,
            Mode::Learning,
            Mode::Assisted,
            Mode::Adaptive,
            Mode::Benchmark,
        ] {
            for live in [false, true] {
                let mut e = Engine::new(io::sink(), mode, live);
                for i in 0..32 {
                    let t = if live {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        now()
                    } else {
                        i
                    };
                    e.observe(Event::Read {
                        us: t,
                        file: "a.pak".into(),
                        offset: i * 16,
                        size: 16,
                    })
                    .unwrap();
                    if i == 0 {
                        assert!(e.candidate().is_none())
                    }
                }
                assert_eq!(
                    e.candidate().is_some(),
                    live && matches!(mode, Mode::Assisted | Mode::Adaptive | Mode::Benchmark)
                );
            }
        }
    }
    #[test]
    fn frame_attribution() {
        let mut s = Schedule::default();
        for phase in 0..4 {
            s.phase = phase;
            s.since = phase as u64 * PERIOD;
            for (dt, valid) in [(0, false), (SETTLE, false), (SETTLE + 20000, true)] {
                let mut e = Event::Frame {
                    us: s.since + dt,
                    frame_us: 16000,
                    arm: None,
                };
                assert_eq!(s.label(&mut e), valid);
                if let Event::Frame { arm, .. } = e {
                    assert_eq!(arm.is_some(), valid);
                    if valid {
                        assert_eq!(
                            arm.unwrap(),
                            if phase == 1 || phase == 2 {
                                "enabled"
                            } else {
                                "disabled"
                            }
                        )
                    }
                }
            }
        }
        assert_eq!(s.frames, [1; 4]);
    }
    #[cfg(unix)]
    #[test]
    fn timed_abba_reads_only_during_enabled_periods() {
        let root = std::env::temp_dir().join(format!("framelab-{}", now()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("sample.pak");
        std::fs::write(&file, [42; 4096]).unwrap();
        let worker = authorized(Mode::Benchmark, Some(root.clone()))
            .unwrap()
            .unwrap();
        worker.pause();
        let mut s = Schedule::default();
        for period in 1..=4 {
            worker.submit(file.to_str().unwrap(), 0, 4096);
            std::thread::sleep(std::time::Duration::from_millis(80));
            s.advance(period * PERIOD, &worker);
        }
        assert_eq!(s.bytes, [0, 4096, 4096, 0]);
        assert!(s.outcome().starts_with("Inconclusive"));
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
