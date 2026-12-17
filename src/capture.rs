// Microsoft-Windows-Kernel-File. Never resolve a name by opening a file.
// Only retain file objects created by the selected process during this trace.
use super::{Event, Result};
use ferrisetw::{
    parser::{Parser, Pointer},
    provider::Provider,
    schema_locator::SchemaLocator,
    trace::UserTrace,
    EventRecord,
};
use std::{
    collections::HashMap,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

pub fn run(pid: u32, mut emit: impl FnMut(Event) -> io::Result<()>) -> Result<()> {
    if pid == 0 || pid == std::process::id() {
        return Err("Choose the game's PID".into());
    }
    let (send, recv) = mpsc::sync_channel(8192);
    let mut files = HashMap::new();
    let mut last = 0;
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Release))?;
    let overflow = Arc::new(AtomicBool::new(false));
    let full = overflow.clone();
    let callback = move |record: &EventRecord, locator: &SchemaLocator| {
        let id = record.event_id();
        if !matches!(id, 12 | 14 | 15) || record.process_id() != pid {
            return;
        }
        let Ok(schema) = locator.event_schema(record) else {
            return;
        };
        let parser = Parser::create(record, &schema);
        let Ok(object) = parser.try_parse::<Pointer>("FileObject") else {
            return;
        };
        match id {
            12 => {
                if let Ok(name) = parser.try_parse::<String>("FileName") {
                    files.insert(*object, name);
                }
            }
            14 => {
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
                let us = (record.raw_timestamp() / 10 - 11_644_473_600_000_000).max(0) as u64;
                if us < last || size == 0 || file.is_empty() {
                    return;
                }
                last = us;
                if send
                    .try_send(Event::Read {
                        us,
                        file: file.clone(),
                        offset,
                        size: size.into(),
                    })
                    .is_err()
                {
                    full.store(true, Ordering::Release);
                }
            }
            _ => {}
        }
    };
    let provider = Provider::by_guid("edd08927-9cc4-4e65-b970-c2560fb5c289")
        .any(0x1a0)
        .add_callback(callback)
        .build();
    let name = format!("FrameLab-{}-{}", std::process::id(), super::now());
    eprintln!("Starting {name} for PID {pid}. Ctrl+C ends capture.");
    let trace = UserTrace::new()
        .named(name)
        .enable(provider)
        .start_and_process()
        .map_err(|e| format!("ETW failed ({e:?}). Check trace privileges."))?;
    while !stop.load(Ordering::Acquire) {
        if overflow.load(Ordering::Acquire) {
            return Err("ETW queue overflow, incomplete capture".into());
        }
        match recv.recv_timeout(Duration::from_millis(250)) {
            Ok(event) => emit(event)?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Err("ETW stopped unexpectedly".into()),
        }
    }
    drop(trace);
    while let Ok(event) = recv.try_recv() {
        emit(event)?;
    }
    eprintln!("Capture ended. Close the console to exit.");
    Ok(())
}
