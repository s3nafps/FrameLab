//! Native Win32 session controller. All controls belong to the main thread.
//! Forward commands to the message loop so callbacks never borrow application state.
use crate::{engine::Mode, Result, Snapshot};
use serde_json::{json, Value};
use std::{
    fmt::Write,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
};

const REFRESH: usize = 101;
const START: usize = 102;
const STOP: usize = 103;
const DASHBOARD: usize = 104;
const MODE: usize = 105;
const CLOSE: usize = 106;
const MODES: [Mode; 5] = [
    Mode::Shadow,
    Mode::Learning,
    Mode::Assisted,
    Mode::Adaptive,
    Mode::Benchmark,
];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
unsafe fn text(hwnd: HWND) -> String {
    let mut buf = vec![0; GetWindowTextLengthW(hwnd).clamp(0, 32767) as usize + 1];
    let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..n as usize])
        .trim()
        .to_owned()
}
unsafe fn set(hwnd: HWND, s: &str) {
    SetWindowTextW(hwnd, wide(s).as_ptr());
}

struct Candidate {
    pid: u32,
    image: PathBuf,
    title: String,
    likely: bool,
}

// Only query image identity. No VM access, process modification or injection.
unsafe fn image_path(pid: u32) -> Option<PathBuf> {
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if process.is_null() {
        return None;
    }
    let mut buf = vec![0; 32768];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
    CloseHandle(process);
    (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

unsafe extern "system" fn enumerate(hwnd: HWND, data: LPARAM) -> i32 {
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == 0
        || pid == std::process::id()
        || IsWindowVisible(hwnd) == 0
        || !GetWindow(hwnd, GW_OWNER).is_null()
    {
        return 1;
    }
    // EnumWindows invokes this synchronously on the calling thread.
    let items = &mut *(data as *mut Vec<Candidate>);
    let title = text(hwnd);
    if !title.is_empty() && !items.iter().any(|c| c.pid == pid) {
        if let Some(image) = image_path(pid) {
            let path = image.to_string_lossy().to_ascii_lowercase();
            let likely = [
                r"\steamapps\common\",
                r"\epic games\",
                r"\gog games\",
                r"\xboxgames\",
                r"\games\",
                "-win64-shipping.exe",
            ]
            .iter()
            .any(|s| path.contains(s));
            items.push(Candidate {
                pid,
                image,
                title,
                likely,
            });
        }
    }
    1
}

unsafe fn refresh(combo: HWND) -> Vec<Candidate> {
    let mut items: Vec<Candidate> = Vec::new();
    EnumWindows(Some(enumerate), &mut items as *mut _ as isize);
    items.sort_by_key(|c| (!c.likely, c.title.to_lowercase()));
    SendMessageW(combo, CB_RESETCONTENT, 0, 0);
    for c in &items {
        let label = format!(
            "{}{}  [{}]   {}",
            if c.likely { "Game candidate  ·  " } else { "" },
            c.image.file_name().unwrap_or_default().to_string_lossy(),
            c.pid,
            c.title
        );
        SendMessageW(combo, CB_ADDSTRING, 0, wide(&label).as_ptr() as isize);
    }
    SendMessageW(combo, CB_SETCURSEL, 0, 0);
    items
}

fn metrics(r: &Value) -> String {
    let mut s=format!("{}   /   {}   /   {}\r\nReads {}    Storage-correlated stutters {}    Overhead {:.2} us/read\r\n",
        r["game"].as_str().unwrap_or(""),r["scenario"].as_str().unwrap_or(""),r["status"].as_str().unwrap_or("Starting"),
        r["reads"],r["storage_stutters"],r["overhead_us"].as_f64().unwrap_or_default());
    if !r["physical"].is_null() {
        let p = &r["physical"];
        let _ = write!(
            s,
            "Physical reads {}   {} bytes   Rejected {}   Dropped {}   Failed {}   Paused {}\r\n",
            p["reads"], p["bytes"], p["rejected"], p["dropped"], p["failed"], p["paused"]
        );
    }
    if let Some(arms) = r["benchmark"].as_object() {
        for (arm, v) in arms {
            let _ = write!(
                s,
                "{arm}    {} frames    median {} ms    p99 {} ms    spikes {}\r\n",
                v["frames"], v["median_ms"], v["p99_ms"], v["spikes"]
            );
        }
    }
    if let Some(bytes) = r["periods"]["bytes"].as_array() {
        let _=write!(s,"\r\nCompleted periods   /   FrameLab prefetch bytes\r\nOFF {}     ON {}     ON {}     OFF {}\r\n",bytes[0],bytes[1],bytes[2],bytes[3]);
        s.push_str("DXGI submission intervals only. Windows may retain cached data between periods.\r\nRepeat the same route each period. Results alone do not establish a performance gain.\r\n");
    }
    if matches!(r["mode"].as_str(), Some("learning" | "benchmark")) {
        return s;
    }
    s.push_str("\r\nAlgorithm      Predicted   Correct   Wrong  Missed   Precision   Recall    F1   Mean/median ms\r\n");
    if let Some(rows) = r["algorithms"].as_array() {
        for a in rows {
            let num = |k: &str| a[k].as_f64().unwrap_or_default();
            let _ = write!(
                s,
                "{:<13} {:>9} {:>9} {:>7} {:>7} {:>9.1}% {:>7.1}% {:>5.1}  {:.2}/{:.2}\r\n",
                a["name"].as_str().unwrap_or(""),
                a["predicted"],
                a["correct"],
                a["incorrect"],
                a["missed"],
                num("precision") * 100.,
                num("recall") * 100.,
                num("f1") * 100.,
                num("mean_ms"),
                num("median_ms")
            );
        }
    }
    let pick = &r["recommendation"];
    if !pick.is_null() {
        let _=write!(s,"\r\nCandidate  {} MiB {}   /   {:.2}% simulated coverage. Verify with a controlled trial.\r\n",pick["mb"],pick["policy"].as_str().unwrap_or(""),pick["coverage"].as_f64().unwrap_or_default()*100.);
    }
    if let Some(rows) = r["algorithms"].as_array() {
        s.push_str("\r\nAlgorithm         Pending    Useful MiB   Wasted MiB    MiB/s   Predictable stutters\r\n");
        for a in rows {
            let mib = |k: &str| a[k].as_f64().unwrap_or_default() / 1048576.;
            let _ = write!(
                s,
                "{:<14} {:>9} {:>13.4} {:>12.4} {:>9.3} {:>8}\r\n",
                a["name"].as_str().unwrap_or(""),
                a["pending"],
                mib("useful"),
                mib("wasted"),
                mib("bytes_per_s"),
                a["predictable"]
            );
        }
    }
    if let Some(rows) = r["budgets"].as_array() {
        s.push_str("\r\nBudget MiB   Policy    Coverage   Occupied MiB   Peak MiB\r\n");
        for b in rows {
            let num = |k: &str| b[k].as_f64().unwrap_or_default();
            let _ = write!(
                s,
                "{:>10}   {:<6} {:>9.2}% {:>14.4} {:>10.4}\r\n",
                b["mb"],
                b["policy"].as_str().unwrap_or(""),
                num("coverage") * 100.,
                num("occupied") / 1048576.,
                num("peak") / 1048576.
            );
        }
    }
    s
}

struct Job {
    stop: Arc<AtomicBool>,
    worker: JoinHandle<std::result::Result<(), String>>,
    report: Snapshot,
}
unsafe extern "system" fn procedure(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            if w >> 16 == 0 || ((w & 0xffff) == MODE && w >> 16 == CBN_SELCHANGE as usize) {
                PostMessageW(h, WM_APP, w, l);
            }
            0
        }
        WM_CLOSE => {
            PostMessageW(h, WM_APP, CLOSE, 0);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(h, msg, w, l),
    }
}

pub fn run() -> Result<()> {
    // HWNDs are created, used and destroyed on this thread. No HWND or raw
    // pointer is passed to the worker, which shares only the snapshot and stop flag.
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = wide("FrameLabSession");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_BTNFACE + 1) as _,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let title = wide("FrameLab   /   Predictive cache validation");
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            860,
            625,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let control =
            |kind: &str, label: &str, id: usize, style: u32, x, y, w, h| -> Result<HWND> {
                let handle = CreateWindowExW(
                    0,
                    wide(kind).as_ptr(),
                    wide(label).as_ptr(),
                    WS_VISIBLE | WS_CHILD | style,
                    x,
                    y,
                    w,
                    h,
                    window,
                    id as _,
                    instance,
                    null(),
                );
                if handle.is_null() {
                    return Err(std::io::Error::last_os_error().into());
                }
                SendMessageW(
                    handle,
                    WM_SETFONT,
                    GetStockObject(DEFAULT_GUI_FONT) as usize,
                    1,
                );
                Ok(handle)
            };
        let combo = WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32;
        let edit = WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32;
        control(
            "STATIC",
            "Game window    /    Confirm the executable and PID. Detection is approximate.",
            0,
            0,
            18,
            14,
            795,
            19,
        )?;
        let games = control("COMBOBOX", "", 0, combo, 18, 36, 672, 270)?;
        let refresh_button = control("BUTTON", "Refresh", REFRESH, WS_TABSTOP, 704, 34, 122, 26)?;
        control("STATIC", "Scenario", 0, 0, 18, 74, 380, 18)?;
        control("STATIC", "Session mode", 0, 0, 430, 74, 375, 18)?;
        let scenario = control("EDIT", "Gameplay", 0, edit, 18, 94, 395, 24)?;
        let mode = control("COMBOBOX", "", MODE, combo, 430, 94, 396, 190)?;
        for m in [
            "Shadow   /   Predictions only",
            "Learning   /   Record access patterns",
            "Assisted   /   High confidence reads",
            "Adaptive   /   Dynamic reads",
            "Benchmark   /   Off, on, on, off · 30 s each",
        ] {
            SendMessageW(mode, CB_ADDSTRING, 0, wide(m).as_ptr() as isize);
        }
        SendMessageW(mode, CB_SETCURSEL, 0, 0);
        control(
            "STATIC",
            "Game asset folder    /    Physical reads require explicit consent for each session.",
            0,
            0,
            18,
            132,
            808,
            19,
        )?;
        let folder = control("EDIT", "", 0, edit, 18, 152, 808, 24)?;
        let start = control(
            "BUTTON",
            "Start session",
            START,
            WS_TABSTOP,
            18,
            190,
            156,
            31,
        )?;
        let stop = control("BUTTON", "Stop", STOP, WS_TABSTOP, 186, 190, 120, 31)?;
        control(
            "BUTTON",
            "Trace dashboard",
            DASHBOARD,
            WS_TABSTOP,
            654,
            190,
            172,
            31,
        )?;
        let output = control(
            "EDIT",
            "",
            0,
            WS_BORDER | WS_VSCROLL | WS_TABSTOP | (ES_READONLY | ES_MULTILINE) as u32,
            18,
            236,
            808,
            297,
        )?;
        SendMessageW(
            output,
            WM_SETFONT,
            GetStockObject(ANSI_FIXED_FONT) as usize,
            1,
        );
        control("STATIC","Use only offline games that explicitly allow monitoring and asset reads. Never use in protected or online matches.",0,0,18,547,810,24)?;
        let selected = |c| SendMessageW(c, CB_GETCURSEL, 0, 0) as usize;
        let enabled = |idle: bool| {
            for h in [games, refresh_button, scenario, mode, start] {
                EnableWindow(h, idle as i32);
            }
            EnableWindow(stop, (!idle) as i32);
            EnableWindow(folder, (idle && selected(mode) >= 2) as i32);
        };
        let mut candidates = refresh(games);
        let mut job: Option<Job> = None;
        let mut closing = false;
        enabled(true);
        set(output,"Shadow Mode never preloads assets. Simulations cannot establish performance gains.\r\nStart an offline game and refresh the window list.\r\nSelect the matching process and start a session. Windows trace access may require administrator privileges.");
        if SetTimer(window, 1, 500, None) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ShowWindow(window, SW_SHOW);
        let mut msg = MSG::default();
        loop {
            let result = GetMessageW(&mut msg, null_mut(), 0, 0);
            if result <= 0 {
                if result < 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                break;
            }
            if msg.hwnd == window && msg.message == WM_TIMER {
                if let Some(j) = &job {
                    let done = j.worker.is_finished();
                    if let Ok(snapshot) = j.report.lock() {
                        if !snapshot["reads"].is_null() {
                            let summary = metrics(&snapshot);
                            if text(output) != summary.trim() {
                                // Preserve the visible metrics when live data changes (EM_GETFIRSTVISIBLELINE, EM_LINESCROLL).
                                let line = SendMessageW(output, 0xCE, 0, 0);
                                set(output, &summary);
                                SendMessageW(output, 0xB6, 0, line);
                            }
                        }
                    }
                    if done {
                        match job.take().unwrap().worker.join() {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => set(output, &format!("Session stopped. {e}")),
                            Err(_) => set(output, "Session worker ended unexpectedly."),
                        }
                        if closing {
                            DestroyWindow(window);
                        } else {
                            enabled(true)
                        }
                    }
                }
            } else if msg.hwnd == window && msg.message == WM_APP {
                match msg.wParam & 0xffff {
                    CLOSE | STOP => {
                        if let Some(j) = &job {
                            closing |= msg.wParam == CLOSE;
                            j.stop.store(true, Ordering::Release);
                            EnableWindow(stop, 0);
                            set(output, "Stopping session and saving results…");
                        } else if msg.wParam == CLOSE {
                            DestroyWindow(window);
                        }
                    }
                    DASHBOARD => {
                        if let Err(e) = std::env::current_exe().and_then(|path| {
                            std::process::Command::new(path).arg("dashboard").spawn()
                        }) {
                            set(output, &e.to_string());
                        }
                    }
                    REFRESH if job.is_none() => {
                        candidates = refresh(games);
                    }
                    MODE if job.is_none() => enabled(true),
                    START if job.is_none() => {
                        let Some(c) = candidates.get(selected(games)) else {
                            set(
                                output,
                                "Choose a game window. Refresh after launching the game.",
                            );
                            continue;
                        };
                        let pid = c.pid;
                        if image_path(pid).as_ref() != Some(&c.image) {
                            set(output, "This process changed or exited. Refresh the list.");
                            continue;
                        }
                        let game = c
                            .image
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        let label = text(scenario);
                        if label.is_empty() {
                            set(output, "Enter a scenario.");
                            continue;
                        }
                        let Some(&chosen) = MODES.get(selected(mode)) else {
                            continue;
                        };
                        let root = if matches!(chosen, Mode::Shadow | Mode::Learning) {
                            None
                        } else {
                            let path = PathBuf::from(text(folder));
                            if !path.is_absolute() || path.parent().is_none() {
                                set(output,"Enter an absolute path to the game asset folder, not a drive root.");
                                continue;
                            }
                            let question=format!("Allow physical prefetch reads for this session?\n\nGame: {game} (PID {pid})\nFolder: {}\nMode: {chosen:?}\n\nSelect Yes only for an offline game that explicitly permits monitoring and asset reads. Never use in protected or online matches. Additional disk traffic may affect gameplay.",path.display());
                            if MessageBoxW(
                                window,
                                wide(&question).as_ptr(),
                                title.as_ptr(),
                                MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
                            ) != IDYES
                            {
                                continue;
                            }
                            Some(path)
                        };
                        enabled(false);
                        set(output, "Starting session…");
                        let flag = Arc::new(AtomicBool::new(false));
                        let report = Arc::new(Mutex::new(json!({})));
                        let (cancel, out) = (flag.clone(), report.clone());
                        let worker = thread::spawn(move || {
                            crate::session(pid, game, label, chosen, root, cancel, out)
                                .map_err(|e| e.to_string())
                        });
                        job = Some(Job {
                            stop: flag,
                            worker,
                            report,
                        });
                    }
                    _ => {}
                }
            } else if IsDialogMessageW(window, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}
