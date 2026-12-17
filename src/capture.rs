// Both providers run in one real-time ETW session, on one ProcessTrace thread.
// Never resolve names by opening files or reading process memory.
use super::{Event, Result};
use ferrisetw::{
    parser::{Parser, Pointer},
    provider::{EventFilter, Provider},
    schema_locator::SchemaLocator,
    trace::{stop_trace_by_name, TraceTrait, UserTrace},
    EventRecord,
};
use std::{
    collections::HashMap,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::QueryDosDeviceW,
    System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
};

// Resolve only direct local disk mappings. Do not turn device, pipe, network
// or unknown names into filesystem paths.
struct Drives(Vec<(String, String)>);

impl Drives {
    fn query() -> Self {
        let mut drives = Vec::new();
        let mut buffer = [0u16; 4096];
        for letter in b'A'..=b'Z' {
            let name = [letter as u16, b':' as u16, 0];
            // SAFETY: name is NUL terminated and buffer has this many UTF-16 units.
            let len =
                unsafe { QueryDosDeviceW(name.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
            // Only the first entry is current. Later entries are old mappings.
            let target = buffer[..len as usize]
                .split(|c| *c == 0)
                .next()
                .unwrap_or_default();
            if let Ok(path) = String::from_utf16(target) {
                if path
                    .to_ascii_lowercase()
                    .starts_with(r"\device\harddiskvolume")
                {
                    drives.push((path, format!("{}:", letter as char)));
                }
            }
        }
        Self(drives)
    }

    fn local(&self, name: &str) -> Option<String> {
        let name = name
            .strip_prefix(r"\??\")
            .or_else(|| name.strip_prefix(r"\\?\"))
            .unwrap_or(name);
        for (device, drive) in &self.0 {
            for prefix in [device, drive] {
                if let Some((head, rest)) = name.split_at_checked(prefix.len()) {
                    if head.eq_ignore_ascii_case(prefix) && rest.starts_with('\\') && rest.len() > 1
                    {
                        return Some(format!("{drive}{rest}"));
                    }
                }
            }
        }
        None
    }
}

// FerrisETW uses ProcessTrace without PROCESS_TRACE_MODE_RAW_TIMESTAMP.
// The event header thus contains FILETIME, independent of the session clock.
fn timestamp(record: &EventRecord) -> Option<u64> {
    let us = u64::try_from(record.raw_timestamp()).ok()? / 10;
    us.checked_sub(11_644_473_600_000_000)
}

#[derive(Clone)]
struct Queue {
    send: mpsc::SyncSender<Event>,
    overflow: Arc<AtomicBool>,
}

impl Queue {
    fn push(&self, event: Event) {
        if self.send.try_send(event).is_err() {
            self.overflow.store(true, Ordering::Release);
        }
    }
}

fn reads(pid: u32, out: Queue) -> Provider {
    let drives = Drives::query();
    let mut files = HashMap::new();
    let mut last = 0;
    // Microsoft-Windows-Kernel-File manifest, Create/Cleanup/Close/Read v0 and v1.
    // The provider is system-wide. Check the entire 32-bit PID before parsing.
    Provider::by_guid("edd08927-9cc4-4e65-b970-c2560fb5c289")
        .any(0x1a0)
        .add_filter(EventFilter::ByEventIds(vec![12, 13, 14, 15]))
        .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
            let id = record.event_id();
            if record.process_id() != pid || !(12..=15).contains(&id) {
                return;
            }
            let Some(us) = timestamp(record) else { return };
            if us < last {
                return;
            }
            last = us;
            let Ok(schema) = locator.event_schema(record) else {
                return;
            };
            let parser = Parser::create(record, &schema);
            let Ok(object) = parser.try_parse::<Pointer>("FileObject") else {
                return;
            };
            if *object == 0 {
                return;
            }
            match id {
                12 => {
                    // An object address may be reused for a different open.
                    files.remove(&*object);
                    if let Some(path) = parser
                        .try_parse::<String>("FileName")
                        .ok()
                        .and_then(|s| drives.local(&s))
                    {
                        files.insert(*object, path);
                    }
                }
                13 | 14 => {
                    files.remove(&*object);
                }
                15 => {
                    let Some(file) = files.get(&*object) else {
                        return;
                    };
                    let Ok(size) = parser.try_parse::<u32>("IOSize") else {
                        return;
                    };
                    let Ok(offset) = parser.try_parse::<u64>("ByteOffset") else {
                        return;
                    };
                    if size == 0 || offset.checked_add(size as u64).is_none() {
                        return;
                    }
                    out.push(Event::Read {
                        us,
                        file: file.clone(),
                        offset,
                        size: size.into(),
                    });
                }
                _ => {}
            }
        })
        .build()
}

// Keep one swap chain so that menus and overlay presents on other chains
// cannot shorten frame intervals. Reselect after two seconds of inactivity.
#[derive(Default)]
struct Presents(Option<(usize, u64)>);
impl Presents {
    fn interval(&mut self, chain: usize, us: u64) -> Option<u64> {
        let Some((previous, last)) = self.0 else {
            self.0 = Some((chain, us));
            return None;
        };
        if us <= last {
            return None;
        }
        if chain != previous {
            if us - last >= 2_000_000 {
                self.0 = Some((chain, us));
            }
            return None;
        }
        self.0 = Some((chain, us));
        Some(us - last)
    }
}

fn presents(pid: u32, out: Queue) -> Provider {
    let mut clock = Presents::default();
    // Microsoft-Windows-DXGI Present_Start and PresentMultiplaneOverlay_Start.
    // These measure application submission intervals, not display latency.
    Provider::by_guid("ca11c036-0102-4a2d-a6ad-f03cfed5d3c9")
        .any(0x2)
        .add_filter(EventFilter::ByEventIds(vec![42, 55]))
        .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
            if record.process_id() != pid || !matches!(record.event_id(), 42 | 55) {
                return;
            }
            let Some(us) = timestamp(record) else { return };
            let Ok(schema) = locator.event_schema(record) else {
                return;
            };
            let parser = Parser::create(record, &schema);
            let Ok(flags) = parser.try_parse::<u32>("Flags") else {
                return;
            };
            if flags & 1 != 0 {
                return;
            } // DXGI_PRESENT_TEST
            let Ok(chain) = parser.try_parse::<Pointer>("pIDXGISwapChain") else {
                return;
            };
            if *chain == 0 {
                return;
            }
            if let Some(frame_us) = clock.interval(*chain, us) {
                out.push(Event::Frame {
                    us,
                    frame_us,
                    arm: None,
                });
            }
        })
        .build()
}

pub fn run(pid: u32, mut emit: impl FnMut(Event) -> io::Result<()>) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Release))?;
    stream(pid, stop, |event| match event {
        Some(e) => emit(e),
        None => Ok(()),
    })
}

pub fn stream(
    pid: u32,
    stop: Arc<AtomicBool>,
    mut emit: impl FnMut(Option<Event>) -> io::Result<()>,
) -> Result<()> {
    if pid == 0 || pid == std::process::id() {
        return Err("Choose the game's PID".into());
    }
    // Hold a handle to the original process. Never follow a reused PID.
    // SAFETY: no pointers are provided, and only wait access is requested.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: OpenProcess returned a new non-null handle, owned only here.
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    let (send, recv) = mpsc::sync_channel(8192);
    let overflow = Arc::new(AtomicBool::new(false));
    let out = Queue {
        send,
        overflow: overflow.clone(),
    };
    let name = format!("FrameLab-{}-{}", std::process::id(), super::now());
    eprintln!("Starting {name} for PID {pid}.");
    let (trace, handle) = UserTrace::new()
        .named(name.clone())
        .enable(reads(pid, out.clone()))
        .enable(presents(pid, out))
        .start()
        .map_err(|e| {
            // FerrisETW may have created the session before a provider failed.
            let _ = stop_trace_by_name(&name);
            format!("ETW failed ({e:?}). Check trace privileges.")
        })?;
    let worker = std::thread::spawn(move || UserTrace::process_from_handle(handle));
    let mut last = 0;
    let result = (|| -> Result<()> {
        while !stop.load(Ordering::Acquire) {
            if overflow.load(Ordering::Acquire) {
                return Err("ETW queue overflow, incomplete capture".into());
            }
            if worker.is_finished() {
                return Err("ETW stopped unexpectedly".into());
            }
            let next = match recv.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => Some(event),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => return Err("ETW queue disconnected".into()),
            };
            // SAFETY: process owns the valid synchronization handle throughout.
            match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
                WAIT_TIMEOUT => {}
                WAIT_OBJECT_0 => break,
                _ => return Err(io::Error::last_os_error().into()),
            }
            if let Some(Event::Read { us, .. } | Event::Frame { us, .. }) = &next {
                // Never reorder or retime a late record to manufacture lead time.
                if *us < last {
                    continue;
                }
                last = *us;
            }
            emit(next)?;
        }
        Ok(())
    })();
    let closed = trace.stop();
    let settled = worker.join();
    result?;
    closed.map_err(|e| format!("Failed to stop ETW: {e:?}"))?;
    settled
        .map_err(|_| "ETW worker panicked")?
        .map_err(|e| format!("ETW processing failed: {e:?}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_drive_boundary() {
        let d = Drives(vec![(r"\Device\HarddiskVolume1".into(), "E:".into())]);
        assert_eq!(
            d.local(r"\Device\HarddiskVolume1\data.pak").as_deref(),
            Some(r"E:\data.pak")
        );
        assert_eq!(d.local(r"\??\e:\file").as_deref(), Some(r"E:\file"));
        assert!(d.local(r"\Device\HarddiskVolume10\x").is_none());
        assert!(d.local(r"\\server\share\file").is_none());
    }
    #[test]
    fn distinct_swap_chains_do_not_mix() {
        let mut p = Presents::default();
        assert_eq!(p.interval(1, 100), None);
        assert_eq!(p.interval(2, 120), None);
        assert_eq!(p.interval(1, 99), None);
        assert_eq!(p.interval(1, 140), Some(40));
        assert_eq!(p.interval(2, 3_000_000), None);
        assert_eq!(p.interval(2, 3_016_667), Some(16_667));
    }
}

// Opt-in integration test for an actual Windows host. No third-party process is targeted.
#[cfg(test)]
mod windows_smoke {
    use super::*;
    use std::{fs, process::Command, time::Instant};

    #[test]
    #[ignore = "subprocess fixture for windows_etw_smoke"]
    fn fixture_reader() {
        let dir = std::env::temp_dir().join(format!("framelab-etw-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("framelab-smoke.pak");
        fs::write(&path, [0x55; 4096]).unwrap();
        for _ in 0..80 {
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(fs::read(&path).unwrap().len(), 4096);
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    #[ignore = "requires real Windows ETW permissions and a local temporary folder"]
    fn windows_etw_smoke() {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "capture::windows_smoke::fixture_reader",
            ])
            .spawn()
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let mut reads = 0;
        let result = stream(child.id(), stop.clone(), |event| {
            if let Some(Event::Read {
                file,
                offset: 0,
                size,
                ..
            }) = event
            {
                if file.ends_with("framelab-smoke.pak") && size > 0 {
                    reads += 1
                }
            }
            if reads >= 2 || started.elapsed() > Duration::from_secs(12) {
                stop.store(true, Ordering::Release);
            }
            Ok(())
        });
        assert!(child.wait().unwrap().success());
        result.unwrap();
        assert!(
            reads >= 2,
            "expected actual fixture reads from Windows ETW, got {reads}"
        );
    }
}
