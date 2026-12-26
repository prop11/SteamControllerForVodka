// Stand-in for vodka.exe: imports XInput the same way, loads the plugin, polls. Args: dll seconds [rumble]
#[repr(C)] #[derive(Default, Debug, PartialEq, Clone, Copy)] struct S { packet: u32, b: u16, lt: u8, rt: u8, a: [i16; 4] }
#[link(name = "xinput1_4", kind = "raw-dylib")] extern "system" { fn XInputGetState(i: u32, s: *mut S) -> u32; fn XInputSetState(i: u32, v: *mut [u16; 2]) -> u32; }
#[link(name = "kernel32", kind = "raw-dylib")] extern "system" { fn LoadLibraryW(p: *const u16) -> usize; }
use std::time::*;
fn main() { unsafe {
    let a: Vec<String> = std::env::args().collect();
    let get = |i| { let mut s = S::default(); (XInputGetState(i, &mut s), s) };
    println!("before {:?}", [0, 1, 2, 3].map(|i| get(i).0));
    let p: Vec<u16> = a[1].encode_utf16().chain([0]).collect();
    println!("loaded {}", LoadLibraryW(p.as_ptr()) != 0);
    let t = Instant::now(); let first = [0, 1, 2, 3].map(|i| get(i).0);
    println!("after {first:?} first poll took {:?}", t.elapsed());
    let Some(slot) = first.iter().position(|r| *r == 0) else { return };
    let slot = slot as u32;
    if a.len() > 3 { println!("rumble {}", XInputSetState(slot, &mut [30000, 30000])); std::thread::sleep(Duration::from_millis(400)); XInputSetState(slot, &mut [0, 0]); }
    let (end, mut last, mut calls, mut worst) = (Instant::now() + Duration::from_secs(a[2].parse().unwrap()), S::default(), 0u64, Duration::ZERO);
    let mut btn = 0u16;
    while Instant::now() < end { let q = Instant::now(); let (r, s) = get(slot); worst = worst.max(q.elapsed()); calls += 1; if r != 0 { println!("lost {r}"); } if s.b != btn { println!("{s:?}"); btn = s.b; } last = s; std::thread::sleep(Duration::from_millis(1)); }
    println!("last {last:?} calls {calls} worst {worst:?}");
} }
