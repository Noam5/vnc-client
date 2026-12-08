//! Manual smoke test on a real display: open a Window over a synthetic
//! 1920x1080 framebuffer, animate a gradient for about two seconds (the second
//! half drawn below half size, through the halving chain), print timings and
//! exit. `cargo run --example window_smoke`
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vnc_client::input::{from_sdl, InputTarget, InputTranslator};
use vnc_client::protocol::framebuffer::{Framebuffer, RectBody, RectUpdate};
use vnc_client::protocol::pixel::PixelFormat;
use vnc_client::protocol::Rect;
use vnc_client::ui::window::Window;

const W: u16 = 1920;
const H: u16 = 1080;

fn frame(fb: &Mutex<Framebuffer>, colour: impl Fn(usize, usize) -> [u8; 3]) {
    let mut data = Vec::with_capacity(usize::from(W) * usize::from(H) * 4);
    for y in 0..usize::from(H) {
        for x in 0..usize::from(W) {
            let [r, g, b] = colour(x, y);
            data.extend_from_slice(&[b, g, r, 0]);
        }
    }
    let rect = Rect { x: 0, y: 0, w: W, h: H };
    fb.lock().unwrap().apply(&[RectUpdate { rect, body: RectBody::Raw(data) }]).unwrap();
}

fn main() -> Result<(), String> {
    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    let mut window = Window::new(&video, W, H, "vnc-client window smoke", 32, "single".into())?;
    let fb = Mutex::new(Framebuffer::new(W, H, PixelFormat::for_bits(32)?));
    let mut pump = sdl.event_pump()?;
    let mut translator = InputTranslator::new();
    println!(
        "renderer {}, window {:?}, viewport {:?}",
        window.renderer_name(),
        window.size(),
        window.viewport()
    );

    let start = Instant::now();
    let mut halved = false;
    let (mut frames, mut drawing) = (0u32, Duration::ZERO);
    while start.elapsed() < Duration::from_secs(2) {
        let events: Vec<_> = pump.poll_iter().collect();
        if translator.translate(&from_sdl(events), &mut window).quit {
            break;
        }
        if !halved && start.elapsed() > Duration::from_secs(1) {
            // Lay out for a small window: below half size, so one halving.
            window.resize(700, 420);
            halved = true;
            println!("after 1 s: viewport {:?}", window.viewport());
        }
        let t = frames as usize;
        frame(&fb, |x, y| [(x / 8 + t * 4) as u8, (y / 5 + t * 2) as u8, 128]);
        let began = Instant::now();
        window.draw(&fb);
        drawing += began.elapsed();
        if std::env::var_os("SMOKE_VERBOSE").is_some() {
            println!("draw {frames}: {:.2} ms", began.elapsed().as_secs_f32() * 1000.0);
        }
        frames += 1;
    }
    println!(
        "{frames} full-frame draws in {:.2} s, {:.2} ms per draw (upload + render + present)",
        start.elapsed().as_secs_f32(),
        drawing.as_secs_f32() * 1000.0 / frames.max(1) as f32
    );

    // A 1px checkerboard halved on this GPU should average to mid-grey.
    frame(&fb, |x, y| if (x + y) % 2 == 0 { [0; 3] } else { [255; 3] });
    window.draw(&fb);
    match window.read_downscaled() {
        Some((w, h, rgba)) => {
            let lo = rgba.chunks(4).flat_map(|p| p[..3].to_vec()).min().unwrap_or(0);
            let hi = rgba.chunks(4).flat_map(|p| p[..3].to_vec()).max().unwrap_or(0);
            println!("halved checkerboard {w}x{h}: channels {lo}..={hi}");
        }
        None => println!("no halving pass ran"),
    }
    Ok(())
}
