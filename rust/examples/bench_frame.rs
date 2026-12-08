//! Frame-path benchmark: `cargo run --release --example bench_frame`
//!
//! Times `Framebuffer::apply` of a 1920x1080 rectangle (Raw at each depth, and
//! ZLib at 32bpp) and, when a display is available, `Window::draw` of the
//! whole dirty frame at 1:1, into a 960x540 viewport, and idle. Prints the
//! median and minimum of 50 runs, one line per measurement.
use std::sync::Mutex;
use std::time::Instant;

use flate2::{Compress, Compression, FlushCompress};
use vnc_client::input::InputTarget;
use vnc_client::protocol::framebuffer::{Framebuffer, RectBody, RectUpdate};
use vnc_client::protocol::pixel::PixelFormat;
use vnc_client::protocol::Rect;
use vnc_client::ui::toolbar::Toolbar;
use vnc_client::ui::window::Window;

const W: u16 = 1920;
const H: u16 = 1080;
const RUNS: usize = 50;

fn pattern(len: usize) -> Vec<u8> {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

fn rect() -> Rect {
    Rect { x: 0, y: 0, w: W, h: H }
}

fn report(label: &str, mut ms: Vec<f64>) -> f64 {
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = ms.len();
    let median = if n % 2 == 1 { ms[n / 2] } else { (ms[n / 2 - 1] + ms[n / 2]) / 2.0 };
    println!("{label}: {median:.2} ms (min {:.2})", ms[0]);
    median
}

/// A desktop-like 32bpp frame (BGRX): a gradient title bar, then flat
/// background with rows of text-like ink stripes. Compresses well, as
/// screens do.
fn desktop_frame() -> Vec<u8> {
    let mut out = Vec::with_capacity(usize::from(W) * usize::from(H) * 4);
    for y in 0..usize::from(H) {
        for x in 0..usize::from(W) {
            let (r, g, b) = if y < 60 {
                ((x * 255 / usize::from(W)) as u8, 96, (y * 4) as u8)
            } else if (4..14).contains(&(y % 20)) && (x * 7 + y / 20 * 13) % 11 < 4 {
                (20, 20, 20)
            } else {
                (240, 240, 240)
            };
            out.extend_from_slice(&[b, g, r, 0]);
        }
    }
    out
}

/// Time `apply` of `timed`. Each run gets a fresh Framebuffer (the ZLib
/// stream is persistent) which first applies `warm` untimed, so the
/// framebuffer's pages and the inflate output buffer are already touched.
/// `warm` and `timed` must belong to one stream (see `zlib_pair`).
fn bench_apply(label: &str, bits: u8, warm: &RectBody, timed: &RectBody) -> f64 {
    let mut times = Vec::new();
    for _ in 0..RUNS {
        let mut fb = Framebuffer::new(W, H, PixelFormat::for_bits(bits).unwrap());
        fb.apply(&[RectUpdate { rect: rect(), body: warm.clone() }]).unwrap();
        let update = [RectUpdate { rect: rect(), body: timed.clone() }];
        let began = Instant::now();
        fb.apply(&update).unwrap();
        times.push(began.elapsed().as_secs_f64() * 1000.0);
    }
    report(label, times)
}

/// Two consecutive ZLib rectangles from one stream (level 6, sync flush
/// after each), as a server sends them.
fn zlib_pair(frames: [&[u8]; 2]) -> [RectBody; 2] {
    let mut c = Compress::new(Compression::new(6), true);
    frames.map(|raw| {
        let (start_in, mut out) = (c.total_in(), Vec::with_capacity(raw.len() + 1024));
        while ((c.total_in() - start_in) as usize) < raw.len() {
            let done = (c.total_in() - start_in) as usize;
            c.compress_vec(&raw[done..], &mut out, FlushCompress::None).unwrap();
            out.reserve(4096);
        }
        // The sync flush is complete once it leaves spare output room.
        loop {
            out.reserve(4096);
            c.compress_vec(&[], &mut out, FlushCompress::Sync).unwrap();
            if out.len() < out.capacity() {
                break;
            }
        }
        RectBody::Zlib(out)
    })
}

fn main() -> Result<(), String> {
    let mut apply32 = 0.0;
    for bits in [32u8, 16, 8] {
        let len = usize::from(W) * usize::from(H) * usize::from(bits / 8);
        let (a, b) = (RectBody::Raw(pattern(len)), RectBody::Raw(pattern(len + 1)[1..].to_vec()));
        let m = bench_apply(&format!("apply {bits}bpp raw"), bits, &a, &b);
        if bits == 32 {
            apply32 = m;
            let noise = (pattern(len), pattern(len + 1)[1..].to_vec());
            let [w, t] = zlib_pair([&noise.0, &noise.1]);
            bench_apply("apply 32bpp zlib (random)", 32, &w, &t);
            let desk = desktop_frame();
            let mut desk2 = desk.clone();
            desk2[4 * 1000 * 100] ^= 0xFF; // a different frame, same character
            let [w, t] = zlib_pair([&desk, &desk2]);
            let size = if let RectBody::Zlib(z) = &t { z.len() } else { 0 };
            println!("(desktop-like frame compresses to {size} bytes)");
            bench_apply("apply 32bpp zlib (desktop-like)", 32, &w, &t);
        }
    }

    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        println!("no display: skipping draw measurements");
        return Ok(());
    }
    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    let mut window = Window::new(&video, W, H, "vnc-client bench", 32, "single".into())?;
    println!("renderer {}, window {:?}, viewport {:?}", window.renderer_name(), window.size(), window.viewport());
    let fb = Mutex::new(Framebuffer::new(W, H, PixelFormat::for_bits(32)?));
    let raw = pattern(usize::from(W) * usize::from(H) * 4);
    let dirty = || {
        fb.lock().unwrap().apply(&[RectUpdate { rect: rect(), body: RectBody::Raw(raw.clone()) }]).unwrap();
    };
    let time_draw = |label: &str, window: &mut Window, make_dirty: bool| {
        window.draw(&fb); // warm-up: texture creation, first upload
        let mut times = Vec::new();
        for _ in 0..RUNS {
            if make_dirty {
                dirty();
            }
            let began = Instant::now();
            window.draw(&fb);
            times.push(began.elapsed().as_secs_f64() * 1000.0);
        }
        report(label, times)
    };

    // The desktop may have clamped the window; ask for the remote's size
    // plus the toolbar height so the frame is drawn at 1:1.
    window.resize(i32::from(W), i32::from(H) + Toolbar::HEIGHT);
    println!("viewport for the 1:1 case: {:?}", window.viewport());
    dirty();
    let draw11 = time_draw("draw 1:1", &mut window, true);
    println!("apply 32bpp raw + draw 1:1: {:.2} ms (target < 5)", apply32 + draw11);
    window.resize(960, 540 + Toolbar::HEIGHT);
    println!("viewport for the halved case: {:?}", window.viewport());
    time_draw("draw 960x540", &mut window, true);
    time_draw("draw idle", &mut window, false);
    Ok(())
}
