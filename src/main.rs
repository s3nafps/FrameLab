#[cfg(windows)]
mod capture;
mod engine;
#[cfg(any(windows, test))]
mod experiment;
#[cfg(windows)]
mod gui;
#[cfg(any(windows, test))]
mod prefetch;
#[cfg(windows)]
use experiment::session;
mod procmon;

use engine::{now, Engine, Event, Mode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    sync::{Arc, Mutex},
    time::Instant,
};
use tiny_http::{Header, Method, Response, Server};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Snapshot = Arc<Mutex<Value>>;

#[derive(Deserialize, Serialize)]
struct Config {
    game: String,
    scenario: String,
    mode: Mode,
    #[serde(default)]
    process: String,
}

fn session_path() -> Result<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(
        env::var_os("FRAMELAB_DATA_ROOT")
            .or_else(|| env::var_os("LOCALAPPDATA"))
            .or_else(|| env::var_os("HOME"))
            .ok_or("Missing user directory")?,
    )
    .join(".framelab");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}-{}", now(), std::process::id()));
    Ok(path)
}

fn analyze(input: impl Read, config: Config, live: bool, output: &Snapshot) -> Result<()> {
    if config.game.trim().is_empty() || config.scenario.trim().is_empty() {
        return Err("Game and scenario required".into());
    }
    let path = session_path()?;
    let mut journal = BufWriter::new(File::create_new(path.with_extension("jsonl"))?);
    writeln!(journal, "{}", json!({"session":config,"live":live}))?;
    let mut engine = Engine::new(journal, config.mode, live);
    let decorate = |mut report: Value, status: &str| {
        report["game"] = json!(config.game);
        report["scenario"] = json!(config.scenario);
        report["status"] = json!(status);
        report["live"] = json!(live);
        report
    };
    let mut last = Instant::now();
    let mut learning_trace =
        if config.mode == Mode::Learning && (!live || config.process.is_empty()) {
            Some(BufWriter::new(File::create_new(
                path.with_extension("trace.jsonl"),
            )?))
        } else {
            None
        };
    let mut publish = |event: Event| -> io::Result<()> {
        if let Some(raw) = &mut learning_trace {
            serde_json::to_writer(&mut *raw, &event)?;
            writeln!(raw)?;
        }
        engine.observe(event)?;
        if live && last.elapsed().as_secs_f32() >= 1. {
            *output.lock().unwrap() = decorate(engine.report(), "Observing");
            last = Instant::now();
        }
        Ok(())
    };
    if live && !config.process.is_empty() {
        #[cfg(windows)]
        {
            let mut raw = BufWriter::new(File::create_new(path.with_extension("trace.jsonl"))?);
            capture::run(config.process.parse()?, |e| {
                serde_json::to_writer(&mut raw, &e)?;
                writeln!(raw)?;
                publish(e)
            })?;
            raw.flush()?;
        }
        #[cfg(not(windows))]
        return Err("ETW requires Windows".into());
    } else if config.process.is_empty() {
        for (idx, line) in BufReader::new(input).lines().enumerate() {
            let line = line?;
            if !line.trim().is_empty() {
                publish(
                    serde_json::from_str(line.trim_start_matches('\u{feff}'))
                        .map_err(|e| format!("line {}: {e}", idx + 1))?,
                )?;
            }
        }
    } else {
        procmon::parse(input, &config.process, publish)?
    }
    if let Some(mut raw) = learning_trace {
        raw.flush()?;
    }
    engine.finish()?;
    let report = decorate(engine.report(), "Complete");
    fs::write(path.with_extension("json"), serde_json::to_vec(&report)?)?;
    *output.lock().unwrap() = report;
    Ok(())
}

fn upload(input: impl Read, output: &Snapshot) -> Result<()> {
    let mut reader = BufReader::new(input);
    let mut meta = String::new();
    reader.by_ref().take(8192).read_line(&mut meta)?;
    let config = serde_json::from_str(&meta)?;
    analyze(reader, config, false, output)
}

fn serve(output: Snapshot, live: bool) -> Result<()> {
    let port = env::var("FRAMELAB_PORT")
        .unwrap_or_else(|_| "0".into())
        .parse::<u16>()?;
    let server = Server::http(("127.0.0.1", port)).map_err(io::Error::other)?;
    let addr = server.server_addr().to_string();
    let url = format!("http://{addr}");
    eprintln!("FrameLab running at {url}. Press Ctrl+C to quit.");
    #[cfg(windows)]
    {
        use std::ptr::{null, null_mut};
        let target: Vec<_> = url.encode_utf16().chain([0]).collect();
        // The URL comes only from our listener address. Use the registered browser.
        let result = unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                null_mut(),
                null(),
                target.as_ptr(),
                null(),
                null(),
                1,
            )
        };
        if result as usize <= 32 {
            eprintln!("Open {url} in your browser.");
        }
    }
    for mut req in server.incoming_requests() {
        let header = |name: &'static str| {
            req.headers()
                .iter()
                .find(|h| h.field.equiv(name))
                .map(|h| h.value.as_str())
        };
        let (status, mime, body) = if header("Host") != Some(&addr) {
            (403, "text/plain", "Invalid host".into())
        } else if req.method() == &Method::Get && req.url() == "/" {
            (
                200,
                "text/html",
                include_str!("../dashboard.html").to_owned(),
            )
        } else if req.method() == &Method::Get && req.url() == "/report" {
            (200, "application/json", output.lock().unwrap().to_string())
        } else if !live
            && req.method() == &Method::Post
            && req.url() == "/run"
            && header("X-FrameLab") == Some("1")
            && header("Origin") == Some(url.as_str())
        {
            match upload(req.as_reader(), &output) {
                Ok(()) => (200, "text/plain", "OK".into()),
                Err(e) => (400, "text/plain", e.to_string()),
            }
        } else {
            (404, "text/plain", "Not found".into())
        };
        let response = Response::from_string(body)
            .with_status_code(status)
            .with_header(
                Header::from_bytes("Content-Type", format!("{mime}; charset=utf-8")).unwrap(),
            )
            .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
            .with_header(Header::from_bytes("X-Frame-Options", "DENY").unwrap());
        let _ = req.respond(response);
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let snapshot = Arc::new(Mutex::new(json!({})));
    #[cfg(windows)]
    if args.is_empty() {
        // Detach a console created for double-click launch, preserve an existing terminal.
        unsafe {
            use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
            let mut ids = [0; 2];
            if GetConsoleProcessList(ids.as_mut_ptr(), 2) == 1 {
                FreeConsole();
            }
        }
        return gui::run();
    }
    if args.is_empty() || args == ["dashboard"] {
        return serve(snapshot, false);
    }
    if args.len() < 3 || !matches!(args[0].as_str(), "live" | "replay" | "capture") {
        return Err("Usage: framelab [capture GAME SCENARIO PID [MODE] | live GAME SCENARIO [MODE] | replay GAME SCENARIO FILE [MODE] [PROCESS.EXE]]".into());
    }
    let live = args[0] != "replay";
    let mode = match args.get(if args[0] == "live" { 3 } else { 4 }) {
        Some(m) => serde_json::from_value(json!(m))?,
        None => Mode::Shadow,
    };
    let config = Config {
        game: args[1].clone(),
        scenario: args[2].clone(),
        mode,
        process: if args[0] == "capture" {
            args.get(3)
                .ok_or("Missing game PID")?
                .parse::<u32>()?
                .to_string()
        } else if live {
            String::new()
        } else {
            args.get(5).cloned().unwrap_or_default()
        },
    };
    if live && !config.process.is_empty() && mode == Mode::Benchmark {
        return Err("Use the Windows session window to consent to timed prefetch trials".into());
    }
    if live {
        let mut initial = Engine::new(io::sink(), mode, true).report();
        initial["status"] = json!("Observing");
        initial["game"] = json!(config.game);
        initial["scenario"] = json!(config.scenario);
        initial["live"] = json!(true);
        *snapshot.lock().unwrap() = initial;
        let output = snapshot.clone();
        std::thread::spawn(move || {
            if let Err(e) = analyze(io::stdin().lock(), config, true, &output) {
                eprintln!("{e}");
                output.lock().unwrap()["status"] = json!(format!("Input error: {e}"));
            }
        });
        serve(snapshot, true)
    } else {
        analyze(
            File::open(args.get(3).ok_or("Missing trace path")?)?,
            config,
            false,
            &snapshot,
        )?;
        println!("{}", snapshot.lock().unwrap());
        Ok(())
    }
}
