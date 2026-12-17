use lru::LruCache;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Write},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64
}
const NAMES: [&str; 6] = [
    "Sequential",
    "Frequency",
    "Recency",
    "Markov",
    "Time series",
    "Hybrid",
];
const MIB: u64 = 1 << 20;
#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Learning,
    Shadow,
    Assisted,
    Adaptive,
    Benchmark,
}
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum Event {
    Read {
        us: u64,
        file: String,
        offset: u64,
        size: u64,
    },
    Frame {
        us: u64,
        frame_us: u64,
        arm: Option<String>,
    },
}
#[derive(Clone, Copy, Hash, PartialEq, Eq, Serialize, Debug)]
struct Region {
    file: usize,
    offset: u64,
    size: u64,
}

#[derive(Default)]
struct Popularity {
    counts: HashMap<Region, u64>,
    top: Option<Region>,
    max: u64,
}
impl Popularity {
    fn add(&mut self, r: Region) {
        let n = self.counts.entry(r).or_default();
        *n += 1;
        if *n > self.max {
            self.max = *n;
            self.top = Some(r)
        }
    }
}

struct Cache {
    mb: u64,
    lru: bool,
    entries: LruCache<Region, u64>,
    used: u64,
    peak: u64,
    loaded: u64,
    hits: u64,
}
impl Cache {
    fn new(mb: u64, lru: bool) -> Self {
        Self {
            mb,
            lru,
            entries: LruCache::unbounded(),
            used: 0,
            peak: 0,
            loaded: 0,
            hits: 0,
        }
    }
    fn request(&mut self, r: Region, t: u64) {
        if self.entries.peek(&r).is_some_and(|&issued| issued < t) {
            self.hits += 1;
            if self.lru {
                self.entries.promote(&r)
            }
        }
    }
    fn admit(&mut self, r: Region, t: u64) {
        let cap = self.mb * MIB;
        if r.size > cap || self.entries.contains(&r) {
            return;
        }
        while self.used > cap - r.size {
            self.used -= self.entries.pop_lru().unwrap().0.size
        }
        self.used += r.size;
        self.peak = self.peak.max(self.used);
        self.loaded += r.size;
        self.entries.put(r, t);
    }
}

#[derive(Default)]
struct Score {
    pending: Option<(Region, u64)>,
    total: u64,
    leads: Vec<u64>,
    useful: u128,
    waste: u128,
    spikes: u64,
    weight: f64,
}
fn median(values: &[u64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    let mid = v.len() / 2;
    let (left, high, _) = v.select_nth_unstable(mid);
    let low = if values.len() % 2 == 0 {
        *left.iter().max().unwrap()
    } else {
        *high
    };
    Some((low as f64 + *high as f64) / 2000.)
}
impl Score {
    fn resolve(&mut self, r: Region, t: u64) -> bool {
        let Some((p, issued)) = self.pending.take() else {
            return false;
        };
        let hit = p == r && issued < t;
        self.weight = 0.9 * self.weight + if hit { 0.1 } else { 0. };
        if hit {
            self.leads.push(t - issued);
            self.useful += p.size as u128
        } else {
            self.waste += p.size as u128
        }
        hit
    }
    fn report(&self, name: &str, n: u64, seconds: f64) -> Value {
        let h = self.leads.len() as u64;
        let done = self.total - self.pending.is_some() as u64;
        json!({"name":name,"predicted":self.total,"pending":self.total-done,"correct":h,"incorrect":done-h,"missed":n-h,
 "precision":ratio(h,done),"recall":ratio(h,n),"f1":2.*ratio(h,n+done),"mean_ms":self.leads.iter().map(|&x|x as f64).sum::<f64>()/h.max(1) as f64/1000.,
 "median_ms":median(&self.leads),"useful":self.useful as f64,"wasted":self.waste as f64,"predictable":self.spikes,
 "bytes_per_s":(self.useful+self.waste) as f64/seconds})
    }
}
fn ratio(n: u64, d: u64) -> f64 {
    n as f64 / d.max(1) as f64
}

pub struct Engine<W> {
    log: W,
    mode: Mode,
    live: bool,
    files: HashMap<String, usize>,
    paths: Vec<String>,
    candidate: Option<Region>,
    backoff_until: u64,
    edges: HashMap<Region, Popularity>,
    freq: Popularity,
    recent: VecDeque<(Region, u64)>,
    scores: [Score; 6],
    caches: Vec<Cache>,
    n: u64,
    first: u64,
    last: u64,
    cost: f64,
    stutters: u64,
    frame_reads: VecDeque<(u64, [bool; 6])>,
    history: VecDeque<Vec<f64>>,
    arms: HashMap<String, Vec<u64>>,
}
impl<W: Write> Engine<W> {
    pub fn new(log: W, mode: Mode, live: bool) -> Self {
        Self {
            log,
            mode,
            live,
            files: Default::default(),
            paths: Vec::new(),
            candidate: None,
            backoff_until: 0,
            edges: Default::default(),
            freq: Default::default(),
            recent: Default::default(),
            scores: std::array::from_fn(|_| Score {
                weight: 0.5,
                ..Default::default()
            }),
            caches: [128, 256, 512, 1024, 2048, 4096]
                .into_iter()
                .flat_map(|m| [Cache::new(m, false), Cache::new(m, true)])
                .collect(),
            n: 0,
            first: 0,
            last: 0,
            cost: 0.,
            stutters: 0,
            frame_reads: Default::default(),
            history: Default::default(),
            arms: Default::default(),
        }
    }
    pub fn observe(&mut self, event: Event) -> io::Result<()> {
        self.candidate = None;
        let start = Instant::now();
        let t = match event {
            Event::Read { us, .. } | Event::Frame { us, .. } => us,
        };
        if t < self.last || self.live && t > now() {
            return Err(io::Error::other("out-of-order or future timestamp"));
        }
        match event {
            Event::Read {
                file, offset, size, ..
            } => {
                if file.is_empty() || size == 0 || offset.checked_add(size).is_none() {
                    return Err(io::Error::other("invalid byte range"));
                }
                let id = self.files.len();
                if !self.files.contains_key(&file) {
                    self.paths.push(file.clone());
                    writeln!(self.log, "{}", json!({"file":file,"id":id}))?
                }
                let file = *self.files.entry(file).or_insert(id);
                self.read(Region { file, offset, size }, t)?;
            }
            Event::Frame { frame_us, arm, .. } => {
                if frame_us == 0 {
                    return Err(io::Error::other("invalid frame duration"));
                }
                if self.mode == Mode::Adaptive && frame_us >= 33000 {
                    self.backoff_until = t.saturating_add(500_000);
                }
                if self.mode == Mode::Benchmark {
                    let a = arm
                        .filter(|a| a == "enabled" || a == "disabled")
                        .ok_or(io::Error::other("expected enabled or disabled arm"))?;
                    self.arms.entry(a).or_default().push(frame_us);
                }
                self.frame_reads
                    .retain(|(at, _)| *at >= t.saturating_sub(frame_us));
                if frame_us >= 33000 && !self.frame_reads.is_empty() {
                    self.stutters += 1;
                    for (i, s) in self.scores.iter_mut().enumerate() {
                        s.spikes += self.frame_reads.iter().any(|(_, hits)| hits[i]) as u64
                    }
                    writeln!(
                        self.log,
                        "{}",
                        json!({"spike_us":t,"matches":self.frame_reads})
                    )?;
                }
                self.frame_reads.clear();
            }
        }
        self.last = t;
        self.cost += start.elapsed().as_secs_f64() * 1e6;
        Ok(())
    }
    fn read(&mut self, r: Region, t: u64) -> io::Result<()> {
        if self.n == 0 {
            self.first = t
        }
        self.n += 1;
        // Resolve every model before training any model on this event.
        let hits: [bool; 6] = std::array::from_fn(|i| self.scores[i].resolve(r, t));
        for c in &mut self.caches {
            c.request(r, t)
        }
        while self
            .frame_reads
            .front()
            .is_some_and(|x| t - x.0 > 10_000_000)
        {
            self.frame_reads.pop_front();
        }
        self.frame_reads.push_back((t, hits));
        writeln!(self.log, "{}", json!({"us":t,"request":r,"hits":hits}))?;
        if let Some(&(prev, _)) = self.recent.back() {
            self.edges.entry(prev).or_default().add(r)
        }
        self.freq.add(r);
        let trend = if self.recent.len() == 2 {
            let (a, x) = self.recent[0];
            let (b, y) = self.recent[1];
            if a.file == r.file && b.file == r.file && x < y && y < t {
                let velocity = (r.offset as f64 - a.offset as f64) / (t - x) as f64;
                let target = r.offset as i128 + (velocity * (t - y) as f64).round() as i128;
                u64::try_from(target)
                    .ok()
                    .map(|offset| Region { offset, ..r })
            } else {
                None
            }
        } else {
            None
        };
        if self.recent.len() == 2 {
            self.recent.pop_front();
        }
        self.recent.push_back((r, t));
        if self.mode == Mode::Learning {
            return Ok(());
        }
        let mut choices = [
            Some(Region {
                offset: r.offset + r.size,
                ..r
            }),
            self.freq.top,
            Some(r),
            self.edges.get(&r).and_then(|p| p.top),
            trend,
            None,
        ];
        for choice in &mut choices {
            *choice = choice.filter(|p| p.offset.checked_add(p.size).is_some())
        }
        let mut best = 0.;
        let mut hybrid = r;
        for p in choices.iter().flatten() {
            let vote = choices
                .iter()
                .zip(&self.scores)
                .filter(|(q, _)| q.as_ref() == Some(p))
                .map(|(_, s)| s.weight)
                .sum::<f64>();
            if vote > best {
                best = vote;
                hybrid = *p
            }
        }
        choices[5] = Some(hybrid);
        let confidence = self.scores[5].weight;
        let admit = match self.mode {
            Mode::Assisted | Mode::Benchmark => confidence >= 0.9,
            Mode::Adaptive => t >= self.backoff_until && confidence >= 0.70,
            _ => true,
        };
        writeln!(
            self.log,
            "{}",
            json!({"predictions":choices,"trigger_us":t,"admit":admit})
        )?;
        if self.live {
            self.log.flush()?
        }
        let issued = if self.live { now() } else { t };
        writeln!(self.log, "{}", json!({"issued_us":issued}))?;
        if self.live {
            self.log.flush()?
        }
        for (s, p) in self.scores.iter_mut().zip(choices) {
            if let Some(p) = p {
                s.pending = Some((p, issued));
                s.total += 1
            }
        }
        if admit {
            if self.live && matches!(self.mode, Mode::Assisted | Mode::Adaptive | Mode::Benchmark) {
                // Scale the read ceiling with recent accuracy, never extend a predicted range.
                let cap = if self.mode != Mode::Adaptive || confidence >= 0.9 {
                    256 * 1024
                } else if confidence >= 0.8 {
                    128 * 1024
                } else {
                    64 * 1024
                };
                self.candidate = Some(Region {
                    size: hybrid.size.min(cap),
                    ..hybrid
                });
            }
            for c in &mut self.caches {
                c.admit(hybrid, issued)
            }
        }
        if self.n <= 10 || self.n % 100 == 0 {
            if self.history.len() == 300 {
                self.history.pop_front();
            }
            self.history.push_back(
                std::iter::once(self.n as f64)
                    .chain(
                        self.scores
                            .iter()
                            .map(|s| ratio(s.leads.len() as u64, self.n)),
                    )
                    .collect(),
            );
        }
        Ok(())
    }
    #[cfg(any(windows, test))]
    pub fn candidate(&self) -> Option<(&str, u64, u64)> {
        self.candidate
            .map(|r| (self.paths[r.file].as_str(), r.offset, r.size))
    }
    pub fn report(&self) -> Value {
        let mut history = self.history.clone();
        if self.n > 0 && history.back().is_some_and(|row| row[0] != self.n as f64) {
            history.push_back(
                std::iter::once(self.n as f64)
                    .chain(
                        self.scores
                            .iter()
                            .map(|s| ratio(s.leads.len() as u64, self.n)),
                    )
                    .collect(),
            );
        }
        let seconds = (self.last - self.first) as f64 / 1e6;
        let mut rows: Vec<_> = self
            .scores
            .iter()
            .zip(NAMES)
            .map(|(s, name)| s.report(name, self.n, seconds))
            .collect();
        rows.sort_by(|a, b| {
            b["f1"]
                .as_f64()
                .unwrap()
                .total_cmp(&a["f1"].as_f64().unwrap())
        });
        let budgets:Vec<_>=self.caches.iter().map(|c|json!({"mb":c.mb,"policy":if c.lru{"LRU"}else{"FIFO"},"coverage":ratio(c.hits,self.n),"occupied":c.used,"peak":c.peak,"loaded":c.loaded})).collect();
        let best = self.caches.iter().map(|c| c.hits).max().unwrap();
        let pick = self
            .caches
            .iter()
            .enumerate()
            .filter(|(_, c)| best > 0 && c.hits * 100 >= best * 95)
            .min_by_key(|(_, c)| (c.mb, best - c.hits))
            .map(|(i, _)| &budgets[i]);
        let arms: HashMap<_, _> = self
            .arms
            .iter()
            .map(|(k,v)|{
            let mut sorted=v.clone();
            sorted.sort_unstable();
            let p99=sorted[(sorted.len()*99).div_ceil(100)-1] as f64/1000.;
            (k,json!({"frames":v.len(),"median_ms":median(v),"p99_ms":p99,"spikes":v.iter().filter(|&&us|us>=33000).count()}))
        })
            .collect();
        json!({"mode":self.mode,"reads":self.n,"storage_stutters":self.stutters,"overhead_us":self.cost/self.n.max(1) as f64,"algorithms":rows,"budgets":budgets,"recommendation":pick,"history":history,"names":NAMES,"benchmark":arms})
    }
    pub fn finish(&mut self) -> io::Result<()> {
        self.log.flush()?;
        if self.n == 0 && self.arms.is_empty() {
            return Err(io::Error::other("no matching events"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
