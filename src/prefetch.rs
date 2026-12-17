//! Explicitly opted-in reads only. All file system operations run off the capture thread.
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    sync::{
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const MAX: usize = 256 * 1024;
const EXTENSIONS: &[&str] = &[
    "pak", "ucas", "utoc", "vpk", "bsa", "ba2", "bundle", "assets", "archive", "rpf", "dds",
    "mesh", "bank", "pck", "wad", "big",
];

#[derive(Default)]
struct Stats {
    reads: u64,
    bytes: u64,
    rejected: u64,
    dropped: u64,
    failed: u64,
    paused: bool,
}

enum Job {
    Read(PathBuf, u64, usize),
    Barrier(SyncSender<()>),
    Stop,
}
pub struct Worker {
    tx: SyncSender<Job>,
    stats: Arc<Mutex<Stats>>,
    thread: Option<JoinHandle<()>>,
    control: Mutex<()>,
}

fn deny() -> io::Error {
    io::Error::other("Expected a local game asset directory without links")
}

fn safe_components(path: &Path) -> bool {
    path.is_absolute()
        && path.components().all(|c| match c {
            Component::RootDir => true,
            Component::Normal(n) => n
                .to_str()
                .is_some_and(|s| !s.contains(':') && !s.ends_with(['.', ' '])),
            #[cfg(windows)]
            Component::Prefix(p) => matches!(p.kind(), std::path::Prefix::Disk(_)),
            _ => false,
        })
}

// Walk from the volume root outward so a junction cannot redirect metadata lookups.
fn check(path: &Path) -> io::Result<()> {
    if !safe_components(path) {
        return Err(deny());
    }
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let m = fs::symlink_metadata(part)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 {
                return Err(deny());
            }
        }
        if m.is_symlink() {
            return Err(deny());
        }
    }
    Ok(())
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDriveTypeW(path: *const u16) -> u32;
        fn QueryDosDeviceW(drive: *const u16, buf: *mut u16, size: u32) -> u32;
        fn GetFinalPathNameByHandleW(
            file: *mut std::ffi::c_void,
            buf: *mut u16,
            size: u32,
            flags: u32,
        ) -> u32;
    }
    pub fn device(root: &Path) -> io::Result<PathBuf> {
        let letter = root.to_str().ok_or_else(deny)?.as_bytes()[0] as u16;
        let drive = [letter, 58, 0];
        let mut buf = [0u16; 1024];
        // The drive buffers are NUL terminated, and buf holds the advertised count.
        if unsafe { GetDriveTypeW([letter, 58, 92, 0].as_ptr()) } != 3
            || unsafe { QueryDosDeviceW(drive.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } == 0
        {
            return Err(deny());
        }
        let end = buf.iter().position(|&c| c == 0).ok_or_else(deny)?;
        let name = String::from_utf16(&buf[..end]).map_err(|_| deny())?;
        if !name.starts_with(r"\Device\HarddiskVolume") {
            return Err(deny());
        }
        Ok(name.into())
    }
    pub fn opened_path(file: &File) -> io::Result<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        let mut buf = vec![0u16; 32768];
        // The handle remains owned by file and the buffer lives through this call.
        let n = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
        } as usize;
        if n == 0 || n >= buf.len() {
            return Err(deny());
        }
        Ok(std::ffi::OsString::from_wide(&buf[..n]).into())
    }
}

fn warm(
    root: &Path,
    canonical_root: &Path,
    path: &Path,
    offset: u64,
    buf: &mut [u8],
) -> io::Result<()> {
    if !path.starts_with(root)
        || !path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|ext| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(ext)))
    {
        return Err(deny());
    }
    check(path)?;
    if !fs::metadata(path)?.is_file() {
        return Err(deny());
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut file = options.open(path)?;
    #[cfg(windows)]
    let opened = win::opened_path(&file)?;
    #[cfg(target_os = "linux")]
    let opened = fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&file)
    ))?;
    #[cfg(any(windows, target_os = "linux"))]
    if opened != path.canonicalize()? || !opened.starts_with(canonical_root) {
        return Err(deny());
    }
    let meta = file.metadata()?;
    if !meta.is_file()
        || offset > meta.len().saturating_sub(buf.len() as u64)
        || meta.len() < buf.len() as u64
    {
        return Err(deny());
    }
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

impl Worker {
    pub fn new(root: PathBuf) -> io::Result<Self> {
        if root.parent().is_none() || !safe_components(&root) {
            return Err(deny());
        }
        #[cfg(windows)]
        let device = win::device(&root)?;
        check(&root)?;
        if !root.is_dir() {
            return Err(deny());
        }
        let canonical_root = root.canonicalize()?;
        let (tx, rx) = mpsc::sync_channel(8);
        let stats = Arc::new(Mutex::new(Stats::default()));
        let state = stats.clone();
        let thread = thread::Builder::new()
            .name("asset-warm".into())
            .spawn(move || {
                let mut buf = vec![0; MAX];
                while let Ok(job) = rx.recv() {
                    match job {
                        Job::Stop => break,
                        Job::Barrier(done) => {
                            let _ = done.send(());
                        }
                        Job::Read(path, offset, len) => {
                            if state.lock().unwrap().paused {
                                state.lock().unwrap().dropped += 1;
                                continue;
                            }
                            #[cfg(windows)]
                            let path = match path.strip_prefix(&device) {
                                Ok(tail) => root.ancestors().last().unwrap().join(tail),
                                Err(_) => path,
                            };
                            let result =
                                warm(&root, &canonical_root, &path, offset, &mut buf[..len]);
                            {
                                let mut s = state.lock().unwrap();
                                match result {
                                    Ok(()) => {
                                        s.reads += 1;
                                        s.bytes += len as u64;
                                    }
                                    Err(e) if e.kind() == io::ErrorKind::Other => s.rejected += 1,
                                    Err(_) => s.failed += 1,
                                }
                            }
                            // At most 64 attempts per second sustained, including failures.
                            thread::sleep(Duration::from_micros(15625));
                        }
                    }
                }
            })?;
        Ok(Self {
            tx,
            stats,
            thread: Some(thread),
            control: Mutex::new(()),
        })
    }

    pub fn submit(&self, file: &str, offset: u64, size: u64) {
        let mut s = self.stats.lock().unwrap();
        if size == 0 || offset.checked_add(size).is_none() || file.len() > 32768 {
            s.rejected += 1;
            return;
        }
        if s.paused
            || self
                .tx
                .try_send(Job::Read(
                    file.into(),
                    offset,
                    size.min(MAX as u64) as usize,
                ))
                .is_err()
        {
            s.dropped += 1
        }
    }
    pub fn stats(&self) -> Value {
        let s = self.stats.lock().unwrap();
        json!({"reads":s.reads,"bytes":s.bytes,"rejected":s.rejected,"dropped":s.dropped,"failed":s.failed,"paused":s.paused})
    }
    pub fn pause(&self) {
        let _guard = self.control.lock().unwrap();
        self.stats.lock().unwrap().paused = true;
        let (done, wait) = mpsc::sync_channel(0);
        if self.tx.send(Job::Barrier(done)).is_ok() {
            let _ = wait.recv();
        }
    }
    pub fn resume(&self) {
        let _guard = self.control.lock().unwrap();
        self.stats.lock().unwrap().paused = false;
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stats.lock().unwrap().paused = true;
        let _ = self.tx.send(Job::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, time::Instant};

    #[test]
    fn worker_limits_scope_and_drains_before_pause_returns() {
        let base = std::env::temp_dir().join(format!(
            "framelab-worker-{}-{}",
            std::process::id(),
            crate::engine::now()
        ));
        fs::create_dir(&base).unwrap();
        let root = base.join("assets");
        fs::create_dir(&root).unwrap();
        let file = root.join("level.PAK");
        let data = vec![7; MAX + 1];
        fs::write(&file, &data).unwrap();
        fs::write(base.join("outside.pak"), b"x").unwrap();
        symlink(&root, base.join("alias")).unwrap();
        symlink(base.join("outside.pak"), root.join("link.pak")).unwrap();
        assert!(Worker::new(base.join("alias")).is_err());
        assert!(Worker::new(".".into()).is_err());
        let worker = Worker::new(root.clone()).unwrap();
        let submit = |p: &Path| worker.submit(p.to_str().unwrap(), 0, 1);
        submit(&root.join("link.pak"));
        submit(&root.join("../outside.pak"));
        submit(&base.join("outside.pak"));
        submit(&root.join("private.txt"));
        worker.submit(file.to_str().unwrap(), MAX as u64, 2);
        worker.submit(file.to_str().unwrap(), 1, MAX as u64 + 1);
        let wait_for = |reads: u64| {
            let start = Instant::now();
            while worker.stats()["reads"] != reads {
                assert!(
                    start.elapsed() < Duration::from_secs(3),
                    "{}",
                    worker.stats()
                );
                thread::sleep(Duration::from_millis(2));
            }
        };
        wait_for(1);
        assert_eq!(worker.stats()["bytes"], MAX);
        assert_eq!(worker.stats()["rejected"], 5);
        for _ in 0..100 {
            submit(&file);
        }
        worker.pause();
        let paused = worker.stats();
        assert_eq!(paused["paused"], true);
        assert_eq!(
            paused["reads"].as_u64().unwrap() + paused["dropped"].as_u64().unwrap(),
            101
        );
        submit(&file);
        assert_eq!(worker.stats()["reads"], paused["reads"]);
        worker.resume();
        submit(&file);
        wait_for(paused["reads"].as_u64().unwrap() + 1);
        drop(worker);
        assert_eq!(fs::read(&file).unwrap(), data);
        fs::remove_dir_all(base).unwrap();
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_buffered_read_fixture() {
    // Exercise Win32 handle resolution independently of ETW and drive discovery.
    let dir = std::env::temp_dir().join(format!("framelab-read-{}", crate::engine::now()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("synthetic.pak");
    fs::write(&path, [1, 2, 3, 4]).unwrap();
    let mut buf = [0; 2];
    let root = dir.canonicalize().unwrap();
    warm(&dir, &root, &path, 1, &mut buf).unwrap();
    assert_eq!(buf, [2, 3]);
    assert!(warm(&dir, &root, &path, 3, &mut buf).is_err());
    assert_eq!(fs::read(&path).unwrap(), [1, 2, 3, 4]);
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}
