//! Roblox Studio in the background: started by this server on a place file,
//! its windows hidden (Studio keeps running at full speed, screenshots
//! included), stopped again when idle. Only the Studio process this server
//! started is ever hidden or closed; a Studio the user opened is left alone.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Window {
    Hidden,
    Minimized,
    Visible,
}

impl Window {
    pub fn parse(s: &str) -> Option<Window> {
        match s.trim().to_ascii_lowercase().as_str() {
            "hidden" | "hide" => Some(Window::Hidden),
            "minimized" | "minimize" | "min" => Some(Window::Minimized),
            "visible" | "show" => Some(Window::Visible),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Window::Hidden => "hidden",
            Window::Minimized => "minimized",
            Window::Visible => "visible",
        }
    }
}

pub struct Running {
    child: Child,
    pub place: PathBuf,
    pub started: Instant,
    pub window: Window,
    windows: Vec<isize>,
    /// suspended while idle: no CPU, no GPU, its RAM given back to Windows
    pub frozen: bool,
    pub frozen_total: Duration,
    frozen_since: Option<Instant>,
    /// its working set was handed back while frozen
    pub trimmed: bool,
}

#[derive(Default)]
pub struct Background {
    pub run: Mutex<Option<Running>>,
    pub last_used: Mutex<Option<Instant>>,
    /// operations that need Studio awake (official calls, start, stop, save)
    busy: std::sync::atomic::AtomicUsize,
}

/// Keeps the background Studio awake while it lives.
pub struct Hold<'a>(&'a Background);

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        self.0.touch(); // idle time counts from the end of the operation
    }
}

impl Background {
    pub fn hold(&self) -> Hold<'_> {
        self.busy.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.touch();
        self.thaw();
        Hold(self)
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(std::sync::atomic::Ordering::Acquire) > 0
    }

    pub fn touch(&self) {
        *self.last_used.lock().unwrap() = Some(Instant::now());
    }

    pub fn idle_for(&self) -> Duration {
        self.last_used.lock().unwrap().map(|t| t.elapsed()).unwrap_or_default()
    }

    /// Is our Studio still running? Forgets it when it exited.
    pub fn alive(&self) -> bool {
        let mut g = self.run.lock().unwrap();
        if let Some(r) = g.as_mut() {
            if matches!(r.child.try_wait(), Ok(None)) {
                return true;
            }
            *g = None;
        }
        false
    }

    pub fn place(&self) -> Option<PathBuf> {
        if !self.alive() {
            return None;
        }
        self.run.lock().unwrap().as_ref().map(|r| r.place.clone())
    }

    pub fn pid(&self) -> Option<u32> {
        self.run.lock().unwrap().as_ref().map(|r| r.child.id())
    }

    /// Start Studio on `place`. Windows are hidden as they appear during start-up;
    /// returns once the process runs (the plugin connects a little later).
    pub fn start(&self, studio_exe: &Path, place: &Path, window: Window) -> Result<u32, String> {
        if self.alive() {
            return Err("a background Studio is already running; stop it first".into());
        }
        let mut c = Command::new(studio_exe);
        c.args(["-task", "EditFile", "-localPlaceFile"]).arg(place);
        crate::runners::scrub_env(&mut c);
        let child = c.spawn().map_err(|e| format!("cannot start Studio: {e}"))?;
        let pid = child.id();
        *self.run.lock().unwrap() = Some(Running {
            child,
            place: place.to_path_buf(),
            started: Instant::now(),
            window,
            windows: vec![],
            frozen: false,
            frozen_total: Duration::ZERO,
            frozen_since: None,
            trimmed: false,
        });
        self.touch();
        Ok(pid)
    }

    /// Give the idle Studio's memory back to Windows and suspend it.
    pub fn freeze(&self) -> bool {
        let mut g = self.run.lock().unwrap();
        let Some(r) = g.as_mut() else { return false };
        if r.frozen || r.window == Window::Visible {
            return false;
        }
        if !matches!(r.child.try_wait(), Ok(None)) {
            return false;
        }
        if win::suspend(&r.child) {
            r.frozen = true;
            r.trimmed = false;
            r.frozen_since = Some(Instant::now());
            return true;
        }
        false
    }

    /// A Studio frozen for a while also hands its working set back to Windows.
    pub fn trim_if_frozen_for(&self, d: Duration) -> bool {
        let mut g = self.run.lock().unwrap();
        let Some(r) = g.as_mut() else { return false };
        if r.frozen && !r.trimmed && r.frozen_since.is_some_and(|t| t.elapsed() >= d) {
            win::trim(&r.child);
            r.trimmed = true;
            return true;
        }
        false
    }

    /// Resume a frozen Studio (a few milliseconds). Safe to call any time.
    pub fn thaw(&self) -> bool {
        let mut g = self.run.lock().unwrap();
        let Some(r) = g.as_mut() else { return false };
        if !r.frozen {
            return false;
        }
        win::thaw(&r.child);
        r.frozen = false;
        if let Some(t) = r.frozen_since.take() {
            r.frozen_total += t.elapsed();
        }
        true
    }

    pub fn is_frozen(&self) -> bool {
        self.run.lock().unwrap().as_ref().is_some_and(|r| r.frozen)
    }

    /// Current physical memory (working set) of our Studio, in MB.
    pub fn memory_mb(&self) -> Option<u64> {
        let g = self.run.lock().unwrap();
        g.as_ref().and_then(|r| win::working_set(&r.child)).map(|b| b / (1024 * 1024))
    }

    /// During start-up Studio opens a splash, then its main window: apply the
    /// window mode to each one as it shows up. Later windows (dialogs) are left
    /// visible on purpose, so a prompt never waits unseen.
    pub fn tame_windows_for(&self, d: Duration) {
        let deadline = Instant::now() + d;
        while Instant::now() < deadline && self.alive() {
            let (pid, mode) = match self.run.lock().unwrap().as_ref() {
                Some(r) => (r.child.id(), r.window),
                None => return,
            };
            if mode != Window::Visible {
                let found = win::visible_windows(pid);
                for h in &found {
                    win::apply(*h, mode);
                }
                if let Some(r) = self.run.lock().unwrap().as_mut() {
                    for h in found {
                        if !r.windows.contains(&h) {
                            r.windows.push(h);
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    pub fn set_window(&self, mode: Window) -> Result<(), String> {
        self.thaw(); // a frozen window cannot repaint
        let mut g = self.run.lock().unwrap();
        let r = g.as_mut().ok_or("no background Studio is running")?;
        let mut hs = r.windows.clone();
        for h in win::visible_windows(r.child.id()) {
            if !hs.contains(&h) {
                hs.push(h);
            }
        }
        for h in &hs {
            win::apply(*h, mode);
        }
        r.windows = hs;
        r.window = mode;
        Ok(())
    }

    /// End our Studio process (after the place was saved and closed) and
    /// clear a lock file it may leave behind.
    pub fn kill(&self) -> Option<PathBuf> {
        self.thaw();
        let mut g = self.run.lock().unwrap();
        let mut r = g.take()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !matches!(r.child.try_wait(), Ok(None)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = r.child.kill();
        let _ = r.child.wait();
        let mut lock = r.place.as_os_str().to_owned();
        lock.push(".lock");
        let _ = std::fs::remove_file(PathBuf::from(lock));
        Some(r.place)
    }
}

/// Show the windows of a Studio process a previous server hid (and resume it,
/// in case that server froze it).
pub fn reveal_process(pid: u32) {
    if !win::is_studio(pid) {
        return; // the pid was reused by something else
    }
    win::resume_pid(pid);
    for h in win::all_windows(pid) {
        win::apply(h, Window::Visible);
    }
}

pub fn process_alive(pid: u32) -> bool {
    win::alive(pid)
}

#[cfg(windows)]
mod win {
    use super::Window;

    type Hwnd = isize;
    type EnumProc = unsafe extern "system" fn(Hwnd, isize) -> i32;

    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    #[link(name = "ntdll")]
    extern "system" {
        fn NtSuspendProcess(h: *mut core::ffi::c_void) -> i32;
        fn NtResumeProcess(h: *mut core::ffi::c_void) -> i32;
    }

    #[repr(C)]
    #[derive(Default)]
    struct MemCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_nonpaged: usize,
        quota_nonpaged: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut core::ffi::c_void;
        fn CloseHandle(h: *mut core::ffi::c_void) -> i32;
        fn GetExitCodeProcess(h: *mut core::ffi::c_void, code: *mut u32) -> i32;
        fn QueryFullProcessImageNameW(h: *mut core::ffi::c_void, flags: u32, name: *mut u16, size: *mut u32) -> i32;
        fn K32EmptyWorkingSet(h: *mut core::ffi::c_void) -> i32;
        fn K32GetProcessMemoryInfo(h: *mut core::ffi::c_void, c: *mut MemCounters, cb: u32) -> i32;
    }

    const QUERY_LIMITED: u32 = 0x1000;
    const SUSPEND_RESUME: u32 = 0x0800;

    pub fn alive(pid: u32) -> bool {
        unsafe {
            let h = OpenProcess(QUERY_LIMITED, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code) != 0 && code == 259; // STILL_ACTIVE
            CloseHandle(h);
            ok
        }
    }

    pub fn is_studio(pid: u32) -> bool {
        unsafe {
            let h = OpenProcess(QUERY_LIMITED, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut buf = [0u16; 1024];
            let mut n = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n) != 0;
            CloseHandle(h);
            ok && String::from_utf16_lossy(&buf[..n as usize]).to_ascii_lowercase().contains("robloxstudio")
        }
    }

    pub fn resume_pid(pid: u32) {
        unsafe {
            let h = OpenProcess(SUSPEND_RESUME, 0, pid);
            if !h.is_null() {
                NtResumeProcess(h);
                CloseHandle(h);
            }
        }
    }

    /// Suspend every thread of the process.
    pub fn suspend(c: &Child) -> bool {
        unsafe { NtSuspendProcess(c.as_raw_handle()) == 0 }
    }

    /// Hand the working set back (Windows keeps the pages compressed or on standby).
    pub fn trim(c: &Child) {
        unsafe {
            K32EmptyWorkingSet(c.as_raw_handle());
        }
    }

    pub fn thaw(c: &Child) {
        unsafe {
            NtResumeProcess(c.as_raw_handle());
        }
    }

    pub fn working_set(c: &Child) -> Option<u64> {
        let mut m = MemCounters { cb: std::mem::size_of::<MemCounters>() as u32, ..Default::default() };
        let ok = unsafe { K32GetProcessMemoryInfo(c.as_raw_handle(), &mut m, m.cb) };
        (ok != 0).then_some(m.working_set as u64)
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(f: EnumProc, l: isize) -> i32;
        fn GetWindowThreadProcessId(h: Hwnd, pid: *mut u32) -> u32;
        fn IsWindowVisible(h: Hwnd) -> i32;
        // async: a window of a suspended or busy process must never block us
        fn ShowWindowAsync(h: Hwnd, cmd: i32) -> i32;
        fn GetWindowTextLengthW(h: Hwnd) -> i32;
        fn GetWindow(h: Hwnd, cmd: u32) -> Hwnd;
    }

    struct All {
        pid: u32,
        out: Vec<Hwnd>,
    }

    unsafe extern "system" fn each_titled(h: Hwnd, l: isize) -> i32 {
        let s = &mut *(l as *mut All);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        // titled, unowned top-level windows: the ones a user would see
        if pid == s.pid && GetWindowTextLengthW(h) > 0 && GetWindow(h, 4) == 0 {
            s.out.push(h);
        }
        1
    }

    /// Titled top-level windows of a process, hidden ones included.
    pub fn all_windows(pid: u32) -> Vec<Hwnd> {
        let mut s = All { pid, out: vec![] };
        unsafe {
            EnumWindows(each_titled, &mut s as *mut All as isize);
        }
        s.out
    }

    struct Search {
        pid: u32,
        out: Vec<Hwnd>,
    }

    unsafe extern "system" fn each(h: Hwnd, l: isize) -> i32 {
        let s = &mut *(l as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        if pid == s.pid && IsWindowVisible(h) != 0 {
            s.out.push(h);
        }
        1
    }

    /// Visible top-level windows of a process.
    pub fn visible_windows(pid: u32) -> Vec<Hwnd> {
        let mut s = Search { pid, out: vec![] };
        unsafe {
            EnumWindows(each, &mut s as *mut Search as isize);
        }
        s.out
    }

    pub fn apply(h: Hwnd, mode: Window) {
        let cmd = match mode {
            Window::Hidden => 0,    // SW_HIDE
            Window::Minimized => 7, // SW_SHOWMINNOACTIVE
            Window::Visible => 9,   // SW_RESTORE
        };
        unsafe {
            ShowWindowAsync(h, cmd);
            if mode == Window::Visible {
                ShowWindowAsync(h, 5); // SW_SHOW
            }
        }
    }
}

#[cfg(not(windows))]
mod win {
    use super::Window;
    pub fn visible_windows(_pid: u32) -> Vec<isize> {
        vec![]
    }
    pub fn apply(_h: isize, _mode: Window) {}
    pub fn all_windows(_pid: u32) -> Vec<isize> {
        vec![]
    }
    pub fn alive(_pid: u32) -> bool {
        false
    }
    pub fn is_studio(_pid: u32) -> bool {
        false
    }
    pub fn resume_pid(_pid: u32) {}
    pub fn suspend(_c: &std::process::Child) -> bool {
        false
    }
    pub fn trim(_c: &std::process::Child) {}
    pub fn thaw(_c: &std::process::Child) {}
    pub fn working_set(_c: &std::process::Child) -> Option<u64> {
        None
    }
}
