//! Presents a Steam Controller (2026) to VODKA as an XInput pad.
//! VODKA loads this from `mods\`. It redirects the host's two XInput imports in memory;
//! real XInput pads always pass straight through.
//! Report layout and settings follow SDL's SDL_hidapi_steam_triton.c (zlib licence).
#![allow(non_snake_case)]
use std::{ffi::c_void, io::Write, mem, ptr::{null, null_mut}, sync::{atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*}, Arc, Condvar, Mutex}, thread, time::{Duration, Instant}};

type H = *mut c_void;
const INVALID: H = -1isize as H;
const NOT_CONNECTED: u32 = 1167;
const VALVE: u16 = 0x28DE;
/// Wired, Bluetooth, and the two wireless pucks.
const PRODUCTS: [u16; 4] = [0x1302, 0x1303, 0x1304, 0x1305];

#[repr(C)] #[derive(Clone, Copy)] struct Guid(u32, u16, u16, [u8; 8]);
#[repr(C)] struct IfData { cb: u32, guid: Guid, flags: u32, reserved: usize }
#[repr(C)] struct Attr { cb: u32, vid: u16, pid: u16, ver: u16 }
#[repr(C)] #[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Pad { pub buttons: u16, pub lt: u8, pub rt: u8, pub lx: i16, pub ly: i16, pub rx: i16, pub ry: i16 }
#[repr(C)] pub struct State { pub packet: u32, pub pad: Pad }
#[repr(C)] pub struct Vibration { pub low: u16, pub high: u16 }
type GetFn = unsafe extern "system" fn(u32, *mut State) -> u32;
type SetFn = unsafe extern "system" fn(u32, *mut Vibration) -> u32;

#[link(name = "kernel32", kind = "raw-dylib")] extern "system" {
    fn CreateFileW(p: *const u16, access: u32, share: u32, sa: *const c_void, disp: u32, flags: u32, t: H) -> H;
    fn ReadFile(h: H, b: *mut u8, n: u32, got: *mut u32, o: *mut c_void) -> i32;
    fn WriteFile(h: H, b: *const u8, n: u32, put: *mut u32, o: *mut c_void) -> i32;
    fn CloseHandle(h: H) -> i32;
    fn GetModuleHandleW(n: *const u16) -> H;
    fn GetModuleHandleExW(f: u32, n: *const u16, h: *mut H) -> i32;
    fn GetModuleFileNameW(h: H, b: *mut u16, n: u32) -> u32;
    fn VirtualProtect(p: *mut c_void, n: usize, new: u32, old: *mut u32) -> i32;
    fn GetCurrentProcessId() -> u32;
}
#[link(name = "user32", kind = "raw-dylib")] extern "system" {
    fn GetForegroundWindow() -> H;
    fn GetWindowThreadProcessId(w: H, pid: *mut u32) -> u32;
}
#[link(name = "hid", kind = "raw-dylib")] extern "system" {
    fn HidD_GetHidGuid(g: *mut Guid);
    fn HidD_GetAttributes(h: H, a: *mut Attr) -> u8;
    fn HidD_GetPreparsedData(h: H, p: *mut H) -> u8;
    fn HidD_FreePreparsedData(p: H) -> u8;
    fn HidP_GetCaps(p: H, caps: *mut [u16; 32]) -> i32;
    fn HidD_SetFeature(h: H, b: *const u8, n: u32) -> u8;
}
#[link(name = "setupapi", kind = "raw-dylib")] extern "system" {
    fn SetupDiGetClassDevsW(g: *const Guid, e: *const u16, w: H, f: u32) -> H;
    fn SetupDiEnumDeviceInterfaces(l: H, d: *const c_void, g: *const Guid, i: u32, o: *mut IfData) -> i32;
    fn SetupDiGetDeviceInterfaceDetailW(l: H, i: *const IfData, d: *mut u32, n: u32, need: *mut u32, x: *mut c_void) -> i32;
    fn SetupDiDestroyDeviceInfoList(l: H) -> i32;
}

struct Handle(H);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle { fn drop(&mut self) { unsafe { CloseHandle(self.0); } } }

struct Device { path: Vec<u16>, pad: Pad, packet: u32, seen: Option<Instant>, writer: Arc<Handle>, out: usize, feature: usize, id: usize }
struct Shared { devices: Vec<Device>, active: Option<usize>, slot: Option<u32>, scanned: bool }
static S: Mutex<Shared> = Mutex::new(Shared { devices: Vec::new(), active: None, slot: None, scanned: false });
static READY: Condvar = Condvar::new();
static WAITED: AtomicBool = AtomicBool::new(false);
static REAL_GET: AtomicUsize = AtomicUsize::new(0);
static REAL_SET: AtomicUsize = AtomicUsize::new(0);
static RUMBLE: AtomicU32 = AtomicU32::new(0);
static MODULE: AtomicUsize = AtomicUsize::new(0);
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

/// The controller streams constantly, so silence means it slept or went out of range.
const NEUTRAL_AFTER: Duration = Duration::from_millis(500);
const GONE_AFTER: Duration = Duration::from_secs(3);

fn lock() -> std::sync::MutexGuard<'static, Shared> { S.lock().unwrap_or_else(|e| e.into_inner()) }
fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

/// The log sits beside the plugin and restarts with each game launch.
fn log(msg: &str) {
    static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
    let mut f = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if f.is_none() {
        let mut b = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(MODULE.load(Relaxed) as H, b.as_mut_ptr(), 1024) } as usize;
        let p = std::path::PathBuf::from(String::from_utf16_lossy(&b[..n])).with_extension("log");
        *f = std::fs::File::create(p).ok();
    }
    if let Some(f) = f.as_mut() { let _ = writeln!(f, "{msg}"); }
}

fn parse(r: &[u8]) -> Option<Pad> {
    // id, seq, buttons u32, triggers 2*i16, sticks 4*i16; common to all three state reports.
    if r.len() < 18 || !matches!(r[0], 0x42 | 0x45 | 0x47) { return None; }
    let b = u32::from_le_bytes([r[2], r[3], r[4], r[5]]);
    let a = |i: usize| i16::from_le_bytes([r[i], r[i + 1]]);
    let trig = |v: i16, click: u32| if b & click != 0 { 255 } else { (v.max(0) >> 7) as u8 };
    const MAP: [(u32, u16); 14] = [
        (0x1, 0x1000), (0x2, 0x2000), (0x4, 0x4000), (0x8, 0x8000), // A B X Y
        (0x2000, 0x1), (0x400, 0x2), (0x1000, 0x4), (0x800, 0x8),   // d-pad up down left right
        (0x40, 0x10), (0x4000, 0x20),                               // start (right), back (left)
        (0x8000, 0x40), (0x20, 0x80),                               // L3 R3
        (0x80000, 0x100), (0x200, 0x200),                           // LB RB
    ];
    let buttons = MAP.iter().filter(|m| b & m.0 != 0).fold(0, |x, m| x | m.1);
    Some(Pad { buttons, lt: trig(a(6), 0x0800_0000), rt: trig(a(8), 0x0080_0000), lx: a(10), ly: a(12), rx: a(14), ry: a(16) })
}

unsafe fn open(path: &[u16], access: u32) -> Option<Handle> {
    let h = CreateFileW(path.as_ptr(), access, 3, null(), 3, 0, null_mut());
    (h != INVALID).then_some(Handle(h))
}

unsafe fn scan() {
    let mut g = mem::zeroed::<Guid>();
    HidD_GetHidGuid(&mut g);
    let list = SetupDiGetClassDevsW(&g, null(), null_mut(), 0x12);
    if list == INVALID { return; }
    for i in 0.. {
        let mut d: IfData = mem::zeroed();
        d.cb = mem::size_of::<IfData>() as u32;
        if SetupDiEnumDeviceInterfaces(list, null(), &g, i, &mut d) == 0 { break; }
        let mut buf = [0u32; 1024];
        buf[0] = 8;
        if SetupDiGetDeviceInterfaceDetailW(list, &d, buf.as_mut_ptr(), 4096, null_mut(), null_mut()) == 0 { continue; }
        let text = std::slice::from_raw_parts((buf.as_ptr() as *const u16).add(2), 2046);
        let path: Vec<u16> = text.iter().copied().take_while(|c| *c != 0).chain([0]).collect();
        // Skip other vendors by path so their devices are never opened.
        if !String::from_utf16_lossy(&path).to_ascii_lowercase().contains("28de") { continue; }
        if lock().devices.iter().any(|x| x.path == path) { continue; }
        attach(path);
    }
    SetupDiDestroyDeviceInfoList(list);
}

unsafe fn attach(path: Vec<u16>) {
    let Some(q) = open(&path, 0) else { return };
    let mut a = Attr { cb: 12, vid: 0, pid: 0, ver: 0 };
    let (mut pp, mut caps) = (null_mut(), [0u16; 32]);
    if HidD_GetAttributes(q.0, &mut a) == 0 || a.vid != VALVE || !PRODUCTS.contains(&a.pid) || HidD_GetPreparsedData(q.0, &mut pp) == 0 { return; }
    HidP_GetCaps(pp, &mut caps);
    HidD_FreePreparsedData(pp);
    let [usage, page, input, out, feature] = [caps[0], caps[1], caps[2], caps[3], caps[4]].map(usize::from);
    if page != 0xFF00 || usage != 1 || input < 18 { return; }
    // Separate handles: a blocking read would otherwise hold up rumble writes.
    let (Some(r), Some(w)) = (open(&path, 0x8000_0000), open(&path, 0xC000_0000)) else {
        return;
    };
    let id = NEXT_ID.fetch_add(1, Relaxed);
    lock().devices.push(Device { path, pad: Pad::default(), packet: 0, seen: None, writer: Arc::new(w), out, feature, id });
    log(&format!("watching {:04X}:{:04X} (interface {id})", a.vid, a.pid));
    thread::spawn(move || {
        let r = r; // move the whole handle, not just its pointer
        let mut b = vec![0u8; input];
        let mut n = 0;
        while ReadFile(r.0, b.as_mut_ptr(), input as u32, &mut n, null_mut()) != 0 {
            let rep = &b[..n as usize];
            let mut s = lock();
            let Some(d) = s.devices.iter_mut().find(|d| d.id == id) else { return };
            if let Some(p) = parse(rep) {
                if p != d.pad || d.seen.is_none() { d.pad = p; d.packet = d.packet.wrapping_add(1); }
                d.seen = Some(Instant::now());
            } else if rep.len() > 1 && matches!(rep[0], 0x46 | 0x79) && rep[1] == 1 {
                d.seen = None;
            }
        }
        lock().devices.retain(|d| d.id != id);
        log(&format!("interface {id} unplugged"));
    });
}

unsafe fn real_get(i: u32, s: *mut State) -> u32 { mem::transmute::<usize, GetFn>(REAL_GET.load(Acquire))(i, s) }
unsafe fn real_set(i: u32, v: *mut Vibration) -> u32 { mem::transmute::<usize, SetFn>(REAL_SET.load(Acquire))(i, v) }
fn real_connected(i: u32) -> bool { unsafe { real_get(i, &mut mem::zeroed()) == 0 } }

/// Launched through Steam with Steam Input on, the game already has a pad for this controller.
fn steam_provides_pad(real: &[bool; 4]) -> bool {
    std::env::var("SteamGameId").is_ok_and(|v| !v.is_empty() && v != "0")
        && unsafe { !GetModuleHandleW(wide("gameoverlayrenderer64.dll").as_ptr()).is_null() }
        && real.contains(&true)
}

fn choose_slot() {
    let real = [0, 1, 2, 3].map(real_connected);
    let steam = steam_provides_pad(&real);
    let mut s = lock();
    let live = |d: &Device| d.seen.is_some_and(|t| t.elapsed() < GONE_AFTER);
    let active = s.active.filter(|a| s.devices.iter().any(|d| d.id == *a && live(d))).or_else(|| s.devices.iter().find(|d| live(d)).map(|d| d.id));
    let slot = if active.is_none() || steam { None } else { s.slot.filter(|i| !real[*i as usize]).or_else(|| (0..4).find(|i| !real[*i as usize])) };
    let changed = slot != s.slot;
    s.active = active;
    s.slot = slot;
    drop(s);
    if changed {
        RUMBLE.store(0, Relaxed);
        match slot {
            Some(i) => log(&format!("Steam Controller connected as XInput pad {i}")),
            None if steam => log("Steam Input already provides a pad; standing by"),
            None => log("Steam Controller disconnected"),
        }
    }
}

fn foreground() -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid); pid == GetCurrentProcessId() }
}

fn manager() {
    log("steam-controller-2 1.0.0 loaded");
    let mut tick = 0u32;
    loop {
        if tick % 20 == 0 { unsafe { scan() } }
        choose_slot();
        {
            // Give a freshly opened controller a moment to send its first report.
            let mut s = lock();
            if !s.scanned && (s.slot.is_some() || s.devices.is_empty() || tick >= 3) { s.scanned = true; READY.notify_all(); }
        }
        if tick % 20 == 0 && foreground() {
            // Turn off the built-in mouse/keyboard emulation. The controller restores it by itself.
            let s = lock();
            let d = s.slot.and(s.active).and_then(|a| s.devices.iter().find(|d| d.id == a)).map(|d| (d.writer.clone(), d.feature));
            drop(s);
            if let Some((w, n)) = d.filter(|d| d.1 >= 6) {
                let mut b = vec![0u8; n];
                b[..6].copy_from_slice(&[1, 0x87, 3, 9, 0, 0]);
                unsafe { HidD_SetFeature(w.0, b.as_ptr(), n as u32); }
            }
        }
        tick = tick.wrapping_add(1);
        thread::sleep(Duration::from_millis(100));
    }
}

fn rumbler() {
    let mut last = 0;
    loop {
        thread::sleep(Duration::from_millis(if last == 0 { 8 } else { 20 }));
        let v = RUMBLE.load(Relaxed);
        if v == 0 && last == 0 { continue; }
        // The controller stops by itself after about 50 ms, so keep resending while it is on.
        let s = lock();
        let d = s.active.and_then(|a| s.devices.iter().find(|d| d.id == a)).map(|d| (d.writer.clone(), d.out));
        drop(s);
        if let Some((w, n)) = d.filter(|d| d.1 >= 10) {
            let mut b = vec![0u8; n];
            b[0] = 0x80;
            b[4..6].copy_from_slice(&(v as u16).to_le_bytes());
            b[7..9].copy_from_slice(&((v >> 16) as u16).to_le_bytes());
            let mut put = 0;
            unsafe { WriteFile(w.0, b.as_ptr(), n as u32, &mut put, null_mut()); }
        }
        last = v;
    }
}

unsafe extern "system" fn hook_get(i: u32, out: *mut State) -> u32 {
    // The host picks its button prompts from the first poll, so let the first scan finish.
    if !WAITED.load(Relaxed) {
        let _ = READY.wait_timeout_while(lock(), Duration::from_millis(600), |s| !s.scanned);
        WAITED.store(true, Relaxed);
    }
    if !out.is_null() {
        let s = lock();
        if s.slot == Some(i) {
            if let Some(d) = s.devices.iter().find(|d| Some(d.id) == s.active) {
                let fresh = d.seen.is_some_and(|t| t.elapsed() < NEUTRAL_AFTER);
                let (packet, pad) = if fresh { (d.packet, d.pad) } else { (d.packet.wrapping_add(1), Pad::default()) };
                *out = State { packet, pad };
                return 0;
            }
            return NOT_CONNECTED;
        }
    }
    real_get(i, out)
}

unsafe extern "system" fn hook_set(i: u32, v: *mut Vibration) -> u32 {
    if !v.is_null() && lock().slot == Some(i) {
        RUMBLE.store((*v).low as u32 | ((*v).high as u32) << 16, Relaxed);
        return 0;
    }
    real_set(i, v)
}

/// Replace one function in the host executable's import table. Returns whether it was found.
unsafe fn patch(name: &str, new: usize, saved: &AtomicUsize) -> bool {
    let base = GetModuleHandleW(null()) as *const u8;
    let u = |o: usize| (base.add(o) as *const u32).read_unaligned() as usize;
    let text = |o: usize| std::ffi::CStr::from_ptr(base.add(o) as *const _).to_bytes();
    let mut d = u(u(0x3C) + 24 + 112 + 8);
    while d != 0 && u(d + 12) != 0 {
        if text(u(d + 12)).to_ascii_lowercase().starts_with(b"xinput") {
            let (names, iat) = (u(d), u(d + 16));
            for k in (0..).map(|k| k * 8).take_while(|k| names != 0 && (base.add(names + k) as *const u64).read_unaligned() != 0) {
                let n = (base.add(names + k) as *const u64).read_unaligned();
                if n >> 63 != 0 || text(n as usize + 2) != name.as_bytes() { continue; }
                let cell = base.add(iat + k) as *mut usize;
                let mut old = 0;
                if VirtualProtect(cell as _, 8, 4, &mut old) == 0 { return false; }
                saved.store(cell.read(), Release);
                (*(cell as *const AtomicUsize)).store(new, Release);
                VirtualProtect(cell as _, 8, old, &mut old);
                return true;
            }
        }
        d += 20;
    }
    false
}

#[no_mangle]
unsafe extern "system" fn DllMain(module: H, reason: u32, _: *mut c_void) -> i32 {
    if reason == 1 {
        MODULE.store(module as usize, Relaxed);
        // Set first: rumble has nowhere to go unless input is hooked too.
        let ok = patch("XInputSetState", hook_set as *const () as usize, &REAL_SET) && patch("XInputGetState", hook_get as *const () as usize, &REAL_GET);
        if ok {
            // Pin the module: its threads and hooks must outlive any FreeLibrary.
            let mut h = null_mut();
            GetModuleHandleExW(5, module as *const u16, &mut h);
            thread::spawn(manager);
            thread::spawn(rumbler);
        } else {
            log("this executable does not import XInputGetState/XInputSetState; nothing was changed");
            return (REAL_SET.load(Relaxed) != 0) as i32;
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rep(id: u8, b: u32, ax: [i16; 6]) -> Vec<u8> {
        let mut r = vec![id, 7];
        r.extend(b.to_le_bytes());
        for a in ax { r.extend(a.to_le_bytes()); }
        r.resize(54, 0xAA);
        r
    }
    #[test] fn axes_and_triggers() {
        for id in [0x42, 0x45, 0x47] {
            let p = parse(&rep(id, 0, [32767, 16384, -32768, 32767, 5, -6])).unwrap();
            assert_eq!(p, Pad { buttons: 0, lt: 255, rt: 128, lx: -32768, ly: 32767, rx: 5, ry: -6 });
        }
    }
    #[test] fn every_button() {
        for (b, x) in [(0x1, 0x1000), (0x2, 0x2000), (0x4, 0x4000), (0x8, 0x8000), (0x2000, 1), (0x400, 2), (0x1000, 4), (0x800, 8), (0x40, 0x10), (0x4000, 0x20), (0x8000, 0x40), (0x20, 0x80), (0x80000, 0x100), (0x200, 0x200), (0x3000_0000, 0), (0x10000, 0)] {
            assert_eq!(parse(&rep(0x42, b, [0; 6])).unwrap().buttons, x, "{b:#x}");
        }
        assert_eq!(parse(&rep(0x42, 0x0880_0000, [0; 6])).map(|p| (p.lt, p.rt)), Some((255, 255)));
    }
    #[test] fn ignores_other_reports() {
        assert!(parse(&rep(0x43, 0, [0; 6])).is_none());
        assert!(parse(&[0x42, 0, 0]).is_none());
    }
}
