use super::*;

fn read(us: u64, offset: u64) -> Event {
    Event::Read {
        us,
        file: "nonexistent/game.pak".into(),
        offset,
        size: 4096,
    }
}

fn shadow() -> Engine<Vec<u8>> {
    Engine::new(Vec::new(), Mode::Shadow, false)
}

fn row<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["algorithms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap()
}

#[test]
fn prediction_precedes_request_and_last_forecast_is_unresolved() {
    let mut e = shadow();
    e.observe(read(100, 0)).unwrap();
    let prefix = e.log.clone();
    let records: Vec<Value> = std::str::from_utf8(&prefix)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let forecast = records
        .iter()
        .find(|v| v["predictions"].is_array())
        .unwrap();
    assert_eq!(
        forecast["predictions"][0],
        json!({"file":0,"offset":4096,"size":4096})
    );
    assert_eq!(records.last().unwrap()["issued_us"], 100);
    assert_eq!(row(&e.report(), "Sequential")["correct"], 0);
    for (t, x) in [(1100, 4096), (3100, 8192), (12100, 12288), (13100, 0)] {
        e.observe(read(t, x)).unwrap();
    }
    e.finish().unwrap();
    assert!(e.log.starts_with(&prefix));
    let report = e.report();
    let s = row(&report, "Sequential");
    assert_eq!(s["predicted"], 5);
    assert_eq!(s["pending"], 1);
    assert_eq!(s["correct"], 3);
    assert_eq!(s["incorrect"], 1);
    assert_eq!(s["missed"], 2);
    assert_eq!(s["precision"], 0.75);
    assert_eq!(s["recall"], 0.6);
    assert_eq!(s["mean_ms"], 4.0);
    assert_eq!(s["median_ms"], 2.0);
    assert_eq!(s["useful"], 12288.0);
    assert_eq!(s["wasted"], 4096.0);
    assert!((s["bytes_per_s"].as_f64().unwrap() - 16384. / 0.013).abs() < 1e-6);
}

#[test]
fn equal_timestamps_delayed_live_events_and_invalid_input_never_earn_hits() {
    for live in [false, true] {
        let mut e = Engine::new(Vec::new(), Mode::Shadow, live);
        e.observe(read(100, 0)).unwrap();
        e.observe(read(if live { 101 } else { 100 }, 0)).unwrap();
        assert!(e.observe(read(99, 0)).is_err());
        assert!(e.observe(read(102, u64::MAX)).is_err());
        if live {
            assert!(e.observe(read(u64::MAX, 0)).is_err());
        }
        assert_eq!(e.report()["reads"], 2);
        assert!(e.scores.iter().all(|s| s.leads.is_empty()));
        assert!(e.caches.iter().all(|c| c.hits == 0));
        assert!(e.report()["recommendation"].is_null());
    }
}

#[test]
fn different_file_or_partial_overlap_is_not_an_exact_hit() {
    let mut e = shadow();
    e.observe(read(1, 0)).unwrap();
    e.observe(Event::Read {
        us: 2,
        file: "other".into(),
        offset: 4096,
        size: 4096,
    })
    .unwrap();
    e.observe(Event::Read {
        us: 3,
        file: "other".into(),
        offset: 8192,
        size: 2048,
    })
    .unwrap();
    assert_eq!(row(&e.report(), "Sequential")["incorrect"], 2);
}

#[test]
fn separate_workloads_rank_independently_and_adapt_to_errors() {
    let mut stream = shadow();
    let mut looped = shadow();
    for i in 0..64 {
        stream.observe(read(i, i * 4096)).unwrap();
        looped.observe(read(i, (i % 2) * 8192)).unwrap();
    }
    let a = stream.report();
    let b = looped.report();
    assert_eq!(a["algorithms"].as_array().unwrap().len(), 6);
    assert_eq!(a["algorithms"][0]["name"], "Sequential");
    assert_eq!(b["algorithms"][0]["name"], "Markov");
    assert_eq!(row(&b, "Markov")["correct"], 61);
    assert_eq!(row(&a, "Time series")["correct"], 61);
    assert!(stream.scores[0].weight > 0.9);
    assert!(looped.scores[0].weight < 0.1);
    assert!(row(&b, "Hybrid")["correct"].as_u64().unwrap() > 40);
}

#[test]
fn cache_eviction_and_capacity_follow_policy() {
    let region = |file| Region {
        file,
        offset: 0,
        size: 64 * MIB,
    };
    for lru in [true, false] {
        let mut c = Cache::new(128, lru);
        c.admit(region(0), 1);
        c.admit(region(1), 2);
        c.request(region(0), 3);
        c.admit(region(2), 4);
        c.admit(region(2), 5);
        c.admit(
            Region {
                size: 129 * MIB,
                ..region(3)
            },
            6,
        );
        assert_eq!(c.entries.contains(&region(0)), lru);
        assert_eq!(c.entries.contains(&region(1)), !lru);
        assert_eq!(c.loaded, 192 * MIB);
        assert_eq!(c.used, 128 * MIB);
        assert_eq!(c.peak, 128 * MIB);
    }
}

#[test]
fn smallest_sufficient_cache_wins() {
    let mut e = shadow();
    for us in 1..10 {
        e.observe(Event::Read {
            us,
            file: "large".into(),
            offset: 0,
            size: 200 * MIB,
        })
        .unwrap();
    }
    let r = e.report();
    let budgets = r["budgets"].as_array().unwrap();
    assert_eq!(budgets.len(), 12);
    for mb in [128, 256, 512, 1024, 2048, 4096] {
        for policy in ["FIFO", "LRU"] {
            assert!(budgets
                .iter()
                .any(|c| c["mb"] == mb && c["policy"] == policy));
        }
    }
    assert_eq!(r["recommendation"]["mb"], 256);
}

#[test]
fn one_spike_per_frame_even_with_multiple_predictable_reads() {
    let mut e = shadow();
    for t in [1, 2, 3] {
        e.observe(read(t, 0)).unwrap();
    }
    for us in [40000, 80000] {
        e.observe(Event::Frame {
            us,
            frame_us: 40000,
            arm: None,
        })
        .unwrap();
    }
    e.observe(read(81000, 0)).unwrap();
    e.observe(Event::Frame {
        us: 90000,
        frame_us: 10000,
        arm: None,
    })
    .unwrap();
    let r = e.report();
    assert_eq!(r["storage_stutters"], 1);
    assert_eq!(row(&r, "Recency")["predictable"], 1);
    assert_eq!(row(&r, "Sequential")["predictable"], 0);
}

#[test]
fn learning_and_confidence_gates_control_simulated_admissions() {
    for mode in [Mode::Learning, Mode::Adaptive, Mode::Assisted] {
        let mut e = Engine::new(Vec::new(), mode, false);
        e.observe(read(1, 0)).unwrap();
        assert!(e.caches.iter().all(|c| c.used == 0));
        for t in 2..11 {
            e.observe(read(t, 0)).unwrap();
        }
        assert_eq!(e.caches[0].used > 0, mode == Mode::Adaptive);
        for t in 11..41 {
            e.observe(read(t, 0)).unwrap();
        }
        assert_eq!(e.caches[0].used > 0, mode != Mode::Learning);
        assert_eq!(e.scores[5].total > 0, mode != Mode::Learning);
    }
}

#[test]
fn benchmark_uses_supplied_frame_labels_only() {
    let mut e = Engine::new(Vec::new(), Mode::Benchmark, false);
    assert!(e.finish().is_err());
    assert!(e
        .observe(Event::Frame {
            us: 1,
            frame_us: 10,
            arm: None
        })
        .is_err());
    for (us, frame_us, arm) in [
        (10000, 10000, "enabled"),
        (30000, 20000, "enabled"),
        (42000, 12000, "disabled"),
    ] {
        e.observe(Event::Frame {
            us,
            frame_us,
            arm: Some(arm.into()),
        })
        .unwrap();
    }
    e.finish().unwrap();
    let r = e.report();
    assert_eq!(
        r["benchmark"]["enabled"],
        json!({"frames":2,"median_ms":15.0,"p99_ms":20.0,"spikes":0})
    );
    assert_eq!(
        r["benchmark"]["disabled"],
        json!({"frames":1,"median_ms":12.0,"p99_ms":12.0,"spikes":0})
    );
}

#[test]
fn adaptive_backs_off_after_a_slow_frame() {
    let mut e = Engine::new(Vec::new(), Mode::Adaptive, false);
    for i in 0..12 {
        e.observe(read(i, 0)).unwrap();
    }
    assert!(e.caches[0].used > 0);
    e.observe(Event::Frame {
        us: 40_000,
        frame_us: 40_000,
        arm: None,
    })
    .unwrap();
    e.observe(read(50_000, 0)).unwrap();
    e.observe(read(550_000, 0)).unwrap();
    let admissions: Vec<_> = std::str::from_utf8(&e.log)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            row["admit"].as_bool()
        })
        .collect();
    assert!(admissions.ends_with(&[true, false, true]));
}
