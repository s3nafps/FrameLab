# Windows design and validation

## Compatibility and evidence

FrameLab uses documented user-mode interfaces. It has no injected modules,
overlay hooks, game-memory reads or writes, kernel driver, input automation,
security exclusions or anti-cheat bypass. It never changes a game's files.
These choices reduce interference. A publisher can still restrict telemetry
or external file access. Detection is a game-window heuristic, never a check
for anti-cheat or permission. The app does not identify or block every
protected game. Do not run it with protected titles. No allowlisting,
code signature or publisher approval is claimed.

* [EnumWindows](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-enumwindows)
  lists top-level windows. FrameLab requests limited image identity access
  for visible window candidates and synchronization access to stop on
  process exit. See [process access rights](https://learn.microsoft.com/en-us/windows/win32/procthread/process-security-and-access-rights).
* [ETW session control](https://learn.microsoft.com/en-us/windows/win32/etw/controlling-event-tracing-sessions)
  and [StartTraceW](https://learn.microsoft.com/en-us/windows/win32/api/evntrace/nf-evntrace-starttracew)
  describe trace privileges and session cost. The providers operate system-wide.
  Event ID filters and PID checks restrict the records consumed. A full
  application queue aborts capture. The kernel can lose events separately.
* The [Kernel-File manifest](https://github.com/repnz/etw-providers-docs/blob/master/Manifests-Win10-18990/Microsoft-Windows-Kernel-File.xml)
  describes file events 12–15. [DXGI events](https://github.com/repnz/etw-providers-docs/blob/master/Manifests-Win10-18990/Microsoft-Windows-DXGI.xml)
  42 and 55 report Present starts. These manifest snapshots describe
  particular builds. Schema and permission behavior must be verified locally.
  [Present](https://learn.microsoft.com/en-us/windows/win32/api/dxgi/nf-dxgi-idxgiswapchain-present)
  can queue frames. A call interval is distinct from the time shown on screen.
* [File caching](https://learn.microsoft.com/en-us/windows/win32/fileio/file-caching)
  and [CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)
  describe ordinary buffered access. FrameLab discards the read buffer and
  relies on Windows for retention. Simulated budgets never reserve RAM.
  The counter records bytes read by FrameLab, including cache hits.

## Real Windows acceptance checks

Use a test PC with a local temporary folder and permission to start the ETW
providers. From a Windows Rust checkout run the following commands.

    cargo test --locked
    cargo test --locked windows_etw_smoke -- --ignored --nocapture

The second command runs a synthetic child process that reads a temporary
4 KiB package. The test requires at least two matching ETW reads. This
manual test is excluded from normal builds and requires a real Windows kernel.

Then exercise the portable and installed copies with a permitted offline DXGI
application. Verify PID selection, default Shadow behavior, denial of physical
consent, successful reads only within the approved folder, stop on target exit,
and submission timing against an independent capture. Run matched routes,
check each of the four benchmark periods, then verify uninstall. These are
outstanding Windows checks. Wine exercises the Windows binary and selected
file APIs but cannot validate kernel ETW, vendor compatibility or game gains.
