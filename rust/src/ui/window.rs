//! The session window: the remote framebuffer in one GPU texture, scaled into
//! a letterboxed viewport under the toolbar. Ported from `Window` in
//! `viewer.py`, with the per-frame CPU work replaced:
//!
//! - only the rectangles the server changed are uploaded
//!   (`SDL_UpdateTexture` with a rect), never the whole frame;
//! - scaling is done by the GPU with linear filtering. Below half size,
//!   linear filtering samples instead of averaging, so the frame is first
//!   halved by render-to-texture passes (each averages 2x2 blocks) until the
//!   remaining factor is 0.5 or more. That stands in for `smoothscale`.
//!
//! The renderer has no vsync: under XWayland a hidden window's present waits
//! on a 1 Hz fallback timer, which would stall input on this thread. Callers
//! draw only when something changed (see [`Window::draw`]).
//!
//! Textures: the crate enables sdl2's `unsafe_textures`, so a [`Texture`] has
//! no lifetime and no destructor. Every texture is freed by
//! `SDL_DestroyRenderer` when the canvas drops; textures replaced while the
//! window lives (the halving chain, evicted text and icons) are destroyed
//! explicitly while the canvas is alive. The canvas lives in a
//! [`PaintCanvas`] together with the cache of text and icon textures drawn on
//! it, so cached textures can never stray to another renderer or outlive
//! theirs. Drop order: [`Window`]'s `Drop` destroys the frame and the halving
//! chain; then its [`PaintCanvas`] field drops, destroying the cache before
//! the canvas itself.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use sdl2::pixels::{Color, PixelFormatEnum};
use sdl2::rect::Rect as SdlRect;
use sdl2::render::{BlendMode, Canvas, Texture};
use sdl2::video::{FullscreenType, Window as SdlWindow};
use sdl2::VideoSubsystem;

use crate::input::{Action, InputTarget};
use crate::protocol::framebuffer::Framebuffer;
use crate::protocol::pixel::next_depth;
use crate::protocol::Rect;
use crate::shortcuts::{DbusBlocker, GlobalShortcuts, KeyboardGrab, KeyboardHandover, ShortcutBlocker};

use super::geometry::{
    initial_size, next_screen, screen_layout, to_remote, to_remote_clamped, viewport_rect, DesktopLayout, RectI,
};
use super::icons::{self, Icon};
use super::text::{Face, Font};
use super::toolbar::Toolbar;
use super::widgets::{Painter, Rgb};

/// Colour of the bars around an image of a different aspect ratio.
pub const LETTERBOX: Rgb = (0, 0, 0);
/// The toolbar's tooltip font, as `SysFont(..., 13)` in Python.
pub const FONT_SIZE: f32 = 13.0;
/// Rendered strings or icons kept per cache before it is emptied.
pub const PAINT_CACHE_LIMIT: usize = 256;
/// More halvings than any real display needs (2^16 : 1).
const MAX_HALVINGS: u32 = 16;
/// Past this many dirty rectangles in one frame, upload the whole frame once.
pub const COALESCE_RECTS: usize = 256;

/// How many times to halve a frame drawn at `scale` before the final linear
/// scale: halve while the remaining factor is below 0.5.
pub fn downscale_steps(scale: f32) -> u32 {
    let mut remaining = scale;
    let mut steps = 0;
    while remaining > 0.0 && remaining < 0.5 && steps < MAX_HALVINGS {
        remaining *= 2.0;
        steps += 1;
    }
    steps
}

/// What toolbar buttons or shortcuts asked of the session since the last
/// [`Window::take_requests`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WindowRequests {
    /// The new colour depth to negotiate.
    pub colours: Option<u8>,
    /// Type the local clipboard into the remote.
    pub paste: bool,
    /// Ask for the whole screen again.
    pub refresh: bool,
    /// The new screen choice, already applied to the pointer.
    pub screen: Option<String>,
    pub disconnect: bool,
}

/// The session window. See the module docs.
pub struct Window {
    /// Streaming RGB888 texture at the remote size.
    frame: Texture,
    /// Render targets at half, quarter, ... size; empty when not shrinking
    /// below half, or when they could not be created.
    chain: Vec<Texture>,
    /// The sizes the chain was last built for.
    chain_sizes: Vec<(u32, u32)>,
    /// The chain no longer matches the frame texture.
    chain_stale: bool,
    /// Upload the whole framebuffer on the next draw.
    reupload: bool,
    /// Something other than the framebuffer changed what is on screen.
    redraw: bool,
    surface: PaintCanvas,
    remote: (u16, u16),
    size: (i32, i32),
    windowed_size: (i32, i32),
    fullscreen: bool,
    viewport: RectI,
    toolbar: Toolbar,
    font: Font,
    grab: KeyboardGrab,
    handover: Rc<RefCell<KeyboardHandover>>,
    colours: u8,
    screen: String,
    layout: Option<DesktopLayout>,
    requests: WindowRequests,
    uploads: usize,
    chain_renders: usize,
}

impl Window {
    /// Open a resizable window showing the remote 1:1 where the desktop
    /// allows it, with an accelerated renderer, or a software one when no
    /// accelerated renderer can be created (see [`Window::renderer_name`]).
    pub fn new(
        video: &VideoSubsystem,
        remote_w: u16,
        remote_h: u16,
        title: &str,
        colours: u8,
        screen: String,
    ) -> Result<Window, String> {
        Self::open(video, remote_w, remote_h, title, colours, screen, Box::new(DbusBlocker), false)
    }

    /// As [`Window::new`], but with a software renderer and the given
    /// shortcut blocker, so tests run on the dummy video driver without D-Bus.
    #[doc(hidden)]
    pub fn new_for_test(
        video: &VideoSubsystem,
        remote_w: u16,
        remote_h: u16,
        title: &str,
        colours: u8,
        screen: String,
        blocker: Box<dyn ShortcutBlocker>,
    ) -> Result<Window, String> {
        Self::open(video, remote_w, remote_h, title, colours, screen, blocker, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        video: &VideoSubsystem,
        remote_w: u16,
        remote_h: u16,
        title: &str,
        colours: u8,
        screen: String,
        blocker: Box<dyn ShortcutBlocker>,
        software: bool,
    ) -> Result<Window, String> {
        let desktop = video.display_bounds(0)?;
        let (win_w, win_h) = initial_size(
            remote_w,
            remote_h,
            desktop.width() as i32,
            desktop.height() as i32,
            Toolbar::HEIGHT,
        );
        let sdl_window = video
            .window(title, win_w.max(1), win_h.max(1))
            .resizable()
            .build()
            .map_err(|e| e.to_string())?;
        let surface = PaintCanvas::new(sdl_window.clone(), software)?;

        let (tex_w, tex_h) = (u32::from(remote_w).max(1), u32::from(remote_h).max(1));
        let mut frame = surface
            .canvas
            .create_texture_streaming(PixelFormatEnum::RGB888, tex_w, tex_h)
            .map_err(|e| e.to_string())?;
        set_linear(&frame);
        frame.set_blend_mode(BlendMode::None);
        // A new texture's contents are undefined: start black, as the
        // framebuffer does.
        let black = vec![0u8; tex_w as usize * tex_h as usize * 4];
        frame.update(None, &black, tex_w as usize * 4).map_err(|e| e.to_string())?;

        // The grab closure owns its own handle on the SDL window (an Rc
        // clone), so the handover can reach it from inside KeyboardGrab.
        let mut grab_window = sdl_window;
        let handover = Rc::new(RefCell::new(KeyboardHandover::new(
            GlobalShortcuts::new(blocker),
            Box::new(move |wanted| {
                grab_window.set_keyboard_grab(wanted);
                grab_window.keyboard_grab()
            }),
        )));
        let apply = handover.clone();
        let grab = KeyboardGrab::new(Box::new(move |wanted| apply.borrow_mut().apply(wanted)));

        let size = (win_w as i32, win_h as i32);
        let mut window = Window {
            frame,
            chain: Vec::new(),
            chain_sizes: Vec::new(),
            chain_stale: false,
            reupload: false,
            redraw: true,
            surface,
            remote: (remote_w, remote_h),
            size,
            windowed_size: size,
            fullscreen: false,
            viewport: (0, 0, 0, 0),
            toolbar: Toolbar::new(size.0),
            font: Font::new(Face::Regular, FONT_SIZE),
            grab,
            handover,
            colours,
            screen,
            layout: None,
            requests: WindowRequests::default(),
            uploads: 1, // the black fill above
            chain_renders: 0,
        };
        window.toolbar.set_colours(colours);
        window.toolbar.set_screen(&window.screen);
        window.toolbar.set_keyboard(window.grab.active());
        window.layout();
        Ok(window)
    }

    fn top_inset(&self) -> i32 {
        if self.fullscreen {
            0
        } else {
            Toolbar::HEIGHT
        }
    }

    fn layout(&mut self) {
        let (rw, rh) = self.remote;
        self.toolbar.layout(self.size.0);
        self.viewport = viewport_rect(rw, rh, self.size.0, self.size.1, self.top_inset());
        self.layout = screen_layout(&self.screen, rw, rh);
        self.redraw = true;
    }

    /// Switch between windowed and desktop fullscreen. The grab follows the
    /// mode: fullscreen is where Alt+Tab should reach the remote.
    pub fn toggle_fullscreen(&mut self) {
        let fullscreen = !self.fullscreen;
        let sdl_window = self.surface.window_mut();
        if fullscreen {
            if sdl_window.set_fullscreen(FullscreenType::Desktop).is_err() {
                // Refused: stay windowed, as if the button was not pressed.
                return;
            }
            let (w, h) = sdl_window.size();
            self.size = (w as i32, h as i32);
        } else {
            // Leaving fullscreen cannot sensibly fail; if SDL disagrees,
            // the size-changed event that follows corrects the layout.
            let _ = sdl_window.set_fullscreen(FullscreenType::Off);
            let (w, h) = self.windowed_size;
            let _ = sdl_window.set_size(w.max(1) as u32, h.max(1) as u32);
            self.size = self.windowed_size;
        }
        self.fullscreen = fullscreen;
        self.toolbar.set_fullscreen(fullscreen);
        // SDL also reports this change as a size event; laying out now means
        // the next frame is right without waiting for it.
        self.layout();
        self.grab.set_fullscreen(fullscreen);
        self.toolbar.set_keyboard(self.grab.active());
    }

    /// Hand the keyboard to the remote, or take it back.
    fn toggle_keyboard(&mut self) {
        self.grab.toggle();
        self.toolbar.set_keyboard(self.grab.active());
        self.redraw = true;
    }

    /// Move to the next colour depth. The label changes at once rather than
    /// waiting for the server, as in Python.
    fn cycle_colours(&mut self) {
        self.colours = next_depth(self.colours);
        self.toolbar.set_colours(self.colours);
        self.requests.colours = Some(self.colours);
        self.redraw = true;
    }

    /// Place the pointer for the next screen choice; takes effect with the
    /// next pointer event.
    fn cycle_screen(&mut self) {
        self.screen = next_screen(&self.screen);
        self.layout = screen_layout(&self.screen, self.remote.0, self.remote.1);
        self.toolbar.set_screen(&self.screen);
        self.requests.screen = Some(self.screen.clone());
        self.redraw = true;
    }

    /// What toolbar buttons and shortcuts asked for since the last call.
    pub fn take_requests(&mut self) -> WindowRequests {
        std::mem::take(&mut self.requests)
    }

    /// Give the desktop its shortcuts and keyboard back. Safe to call more
    /// than once.
    pub fn release_keyboard(&mut self) {
        self.handover.borrow_mut().release();
    }

    /// True when the toolbar, the layout or the mode changed since the last
    /// [`Window::draw`], so the window needs drawing even without a new frame.
    pub fn needs_redraw(&self) -> bool {
        self.redraw
    }

    /// Forget what the GPU holds: re-upload the whole framebuffer and re-run
    /// the halving passes on the next draw. For `SDL_RENDER_TARGETS_RESET`
    /// and `SDL_RENDER_DEVICE_RESET`.
    pub fn invalidate(&mut self) {
        self.reupload = true;
        self.chain_stale = true;
        self.redraw = true;
    }

    /// The SDL renderer in use, such as `opengl` or `software`.
    pub fn renderer_name(&self) -> String {
        self.surface.renderer_name()
    }

    pub fn colours(&self) -> u8 {
        self.colours
    }

    pub fn screen(&self) -> &str {
        &self.screen
    }

    /// The remote desktop the screen choice implies, if not a single screen.
    pub fn desktop_layout(&self) -> Option<DesktopLayout> {
        self.layout
    }

    pub fn toolbar(&self) -> &Toolbar {
        &self.toolbar
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// Whether the keyboard is actually handed to the remote right now.
    pub fn keyboard_grabbed(&self) -> bool {
        self.grab.active()
    }

    /// The window size the layout is computed for.
    pub fn size(&self) -> (i32, i32) {
        self.size
    }

    /// Where the remote image is drawn, in window pixels.
    pub fn viewport(&self) -> RectI {
        self.viewport
    }

    /// Texture uploads so far, for tests.
    #[doc(hidden)]
    pub fn uploads(&self) -> usize {
        self.uploads
    }

    /// Halving chain renders so far, for tests.
    #[doc(hidden)]
    pub fn chain_renders(&self) -> usize {
        self.chain_renders
    }

    /// Width, height and RGBA bytes of the last halving pass, for tests.
    #[doc(hidden)]
    pub fn read_downscaled(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        let texture = self.chain.last_mut()?;
        let q = texture.query();
        let (w, h) = (q.width, q.height);
        let mut pixels = None;
        self.surface
            .canvas
            .with_texture_canvas(texture, |c| {
                pixels = c.read_pixels(SdlRect::new(0, 0, w, h), PixelFormatEnum::RGBA32).ok();
            })
            .ok()?;
        pixels.map(|p| (w, h, p))
    }

    /// RGB of one window pixel as last presented, for tests (software
    /// renderer only: other renderers discard the frame on present).
    #[doc(hidden)]
    pub fn read_pixel(&self, x: i32, y: i32) -> Option<Rgb> {
        let px = self.surface.canvas.read_pixels(SdlRect::new(x, y, 1, 1), PixelFormatEnum::RGBA32).ok()?;
        Some((px[0], px[1], px[2]))
    }

    /// Present the framebuffer: upload what changed, then scale it into the
    /// viewport and draw the toolbar over it.
    ///
    /// Call it only when the framebuffer reported a new frame or
    /// [`Window::needs_redraw`] is true (and not while minimised): every
    /// call renders and presents a whole window.
    pub fn draw(&mut self, fb: &Mutex<Framebuffer>) {
        let uploaded = {
            // A network thread that panicked mid-update leaves pixels that
            // are still worth showing.
            let mut fb = fb.lock().unwrap_or_else(PoisonError::into_inner);
            let dirty = fb.take_dirty();
            let (fw, fh) = (fb.width(), fb.height());
            let changed = self.reupload || !dirty.is_empty();
            if self.reupload || coalesce(&dirty, fw, fh) {
                self.upload(fb.pixels(), fw, fh, Rect { x: 0, y: 0, w: fw, h: fh });
            } else {
                for r in &dirty {
                    self.upload(fb.pixels(), fw, fh, *r);
                }
            }
            self.reupload = false;
            changed
        };

        self.prepare_chain();
        if !self.chain.is_empty() && (uploaded || self.chain_stale) {
            self.render_chain();
        }

        self.surface.clear(LETTERBOX);
        let (x, y, w, h) = self.viewport;
        if w > 0 && h > 0 {
            let source = self.chain.last().unwrap_or(&self.frame);
            let _ = self.surface.canvas.copy(source, None, SdlRect::new(x, y, w as u32, h as u32));
        }
        if self.toolbar.visible() {
            let mut painter = self.surface.painter();
            self.toolbar.draw(&mut painter, &self.font);
        }
        self.surface.present();
        self.redraw = false;
    }

    /// Upload one changed rectangle, clipped to the framebuffer and texture.
    fn upload(&mut self, pixels: &[u32], fw: u16, fh: u16, r: Rect) {
        let Some(span) = upload_span(r, fw, fh, self.remote) else {
            return;
        };
        let Some(rows) = pixels.get(span.start..span.end) else {
            return;
        };
        let rect = SdlRect::new(span.x as i32, span.y as i32, span.w as u32, span.h as u32);
        if self.frame.update(rect, as_bytes(rows), usize::from(fw) * 4).is_ok() {
            self.uploads += 1;
        }
    }

    /// Build (or drop) the halving chain for the current viewport.
    fn prepare_chain(&mut self) {
        let (rw, rh) = (u32::from(self.remote.0), u32::from(self.remote.1));
        let (_, _, vw, vh) = self.viewport;
        let mut sizes = Vec::new();
        if vw > 0 && vh > 0 && rw > 0 && rh > 0 && self.surface.canvas.render_target_supported() {
            let scale = (vw as f32 / rw as f32).max(vh as f32 / rh as f32);
            let (mut w, mut h) = (rw, rh);
            for _ in 0..downscale_steps(scale) {
                w = (w / 2).max(1);
                h = (h / 2).max(1);
                sizes.push((w, h));
            }
        }
        if sizes == self.chain_sizes {
            return;
        }
        self.destroy_chain();
        for &(w, h) in &sizes {
            let format = self.surface.canvas.default_pixel_format();
            match self.surface.canvas.create_texture_target(format, w, h) {
                Ok(mut t) => {
                    set_linear(&t);
                    t.set_blend_mode(BlendMode::None);
                    self.chain.push(t);
                }
                Err(_) => {
                    // Without the chain the image is still shown, only
                    // linearly scaled.
                    self.destroy_chain();
                    break;
                }
            }
        }
        // Recorded even after a failure, so it is not retried every frame.
        self.chain_sizes = sizes;
        self.chain_stale = true;
    }

    fn render_chain(&mut self) {
        for i in 0..self.chain.len() {
            let (done, rest) = self.chain.split_at_mut(i);
            let source = if i == 0 { &self.frame } else { &done[i - 1] };
            let _ = self.surface.canvas.with_texture_canvas(&mut rest[0], |c| {
                let _ = c.copy(source, None, None);
            });
        }
        self.chain_stale = false;
        self.chain_renders += 1;
    }

    fn destroy_chain(&mut self) {
        for t in self.chain.drain(..) {
            // SAFETY: the canvas that created the texture is alive (it is in
            // self.surface), and the texture is not used after this.
            unsafe { t.destroy() };
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // Free the textures while their renderer still exists; the surface
        // (cache, then canvas and renderer) drops after this, with the fields.
        self.destroy_chain();
        // SAFETY: the renderer is alive; `frame` is never used again, and
        // SDL_DestroyRenderer will not see it twice (SDL unlinks it).
        unsafe { sdl2::sys::SDL_DestroyTexture(self.frame.raw()) };
    }
}

impl InputTarget for Window {
    fn to_remote(&self, pos: (i32, i32)) -> Option<(u16, u16)> {
        let (rw, rh) = self.remote;
        let remote = to_remote(pos, self.viewport, rw, rh)?;
        Some(match &self.layout {
            Some(layout) => layout.place(remote, rw, rh),
            None => remote,
        })
    }

    fn to_remote_clamped(&self, pos: (i32, i32)) -> Option<(u16, u16)> {
        let (rw, rh) = self.remote;
        let remote = to_remote_clamped(pos, self.viewport, rw, rh)?;
        Some(match &self.layout {
            Some(layout) => layout.place(remote, rw, rh),
            None => remote,
        })
    }

    fn toolbar_consumes(&self, pos: (i32, i32)) -> bool {
        self.toolbar.consumes(pos)
    }

    fn toolbar_action_at(&self, pos: (i32, i32)) -> Option<Action> {
        self.toolbar.action_at(pos)
    }

    fn toolbar_visible(&self) -> bool {
        self.toolbar.visible()
    }

    fn toolbar_hovered(&self) -> Option<usize> {
        self.toolbar.hovered()
    }

    fn pointer_moved(&mut self, pos: (i32, i32)) {
        let before = (self.toolbar.visible(), self.toolbar.hovered());
        self.toolbar.pointer_moved(pos);
        if (self.toolbar.visible(), self.toolbar.hovered()) != before {
            self.redraw = true;
        }
    }

    fn pointer_left(&mut self) {
        if self.toolbar.hovered().is_some() {
            self.redraw = true;
        }
        self.toolbar.pointer_left();
    }

    fn resize(&mut self, w: i32, h: i32) {
        self.size = (w.max(0), h.max(0));
        if !self.fullscreen {
            self.windowed_size = self.size;
        }
        self.layout();
    }

    fn set_focused(&mut self, focused: bool) {
        let before = self.grab.active();
        self.grab.set_focused(focused);
        self.toolbar.set_keyboard(self.grab.active());
        if self.grab.active() != before {
            self.redraw = true;
        }
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::Fullscreen => self.toggle_fullscreen(),
            Action::Keyboard => self.toggle_keyboard(),
            Action::Colours => self.cycle_colours(),
            Action::Screen => self.cycle_screen(),
            Action::Refresh => self.requests.refresh = true,
            Action::Paste => self.requests.paste = true,
            Action::Disconnect => self.requests.disconnect = true,
        }
    }
}

/// The part of a dirty rectangle to upload, and the range of the pixel slice
/// SDL reads for it: `h` rows of `w` pixels, a framebuffer width apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UploadSpan {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    start: usize,
    end: usize,
}

/// Clip `r` to the framebuffer (`fw` x `fh`) and the texture; None if
/// nothing is left. `SDL_UpdateTexture` does not check the slice it is given,
/// so this is what keeps the upload in bounds.
fn upload_span(r: Rect, fw: u16, fh: u16, texture: (u16, u16)) -> Option<UploadSpan> {
    let (limit_w, limit_h) = (fw.min(texture.0), fh.min(texture.1));
    if r.x >= limit_w || r.y >= limit_h {
        return None;
    }
    let w = r.w.min(limit_w - r.x);
    let h = r.h.min(limit_h - r.y);
    if w == 0 || h == 0 {
        return None;
    }
    let stride = usize::from(fw);
    let (x, y, w, h) = (usize::from(r.x), usize::from(r.y), usize::from(w), usize::from(h));
    let start = y * stride + x;
    // The last row ends after w pixels, not a whole stride.
    let end = (y + h - 1) * stride + x + w;
    Some(UploadSpan { x, y, w, h, start, end })
}

/// Whether one whole-frame upload beats uploading `dirty` rect by rect: too
/// many rects, or together they cover at least the frame's area.
fn coalesce(dirty: &[Rect], fw: u16, fh: u16) -> bool {
    if dirty.is_empty() {
        return false;
    }
    if dirty.len() > COALESCE_RECTS {
        return true;
    }
    let area: u64 = dirty.iter().map(|r| u64::from(r.w) * u64::from(r.h)).sum();
    area >= u64::from(fw) * u64::from(fh)
}

/// XRGB8888 pixels as the bytes SDL reads for an RGB888 texture.
fn as_bytes(pixels: &[u32]) -> &[u8] {
    // SAFETY: u8 has alignment 1 and every byte of a u32 is initialised, so
    // the same memory viewed as 4x as many bytes is valid for the borrow.
    unsafe { std::slice::from_raw_parts(pixels.as_ptr().cast::<u8>(), std::mem::size_of_val(pixels)) }
}

fn set_linear(texture: &Texture) {
    // SAFETY: the texture is alive; this only sets its sampling mode.
    unsafe {
        sdl2::sys::SDL_SetTextureScaleMode(texture.raw(), sdl2::sys::SDL_ScaleMode::SDL_ScaleModeLinear);
    }
}

/// A window's canvas together with the textures [`SdlPainter`] caches on it.
/// Keeping them in one value is what makes the cache sound: its textures are
/// only ever drawn on, and destroyed with, the renderer that made them.
pub struct PaintCanvas {
    // Declared first, and emptied in Drop before the canvas goes.
    cache: PaintCache,
    canvas: Canvas<SdlWindow>,
}

impl PaintCanvas {
    /// A canvas on `window`: accelerated, falling back to software when no
    /// accelerated renderer can be made, or software only if asked. No vsync
    /// (see the module docs).
    pub fn new(window: SdlWindow, software_only: bool) -> Result<PaintCanvas, String> {
        let accelerated = if software_only {
            None
        } else {
            window.clone().into_canvas().accelerated().build().ok()
        };
        let mut canvas = match accelerated {
            Some(canvas) => canvas,
            None => window.into_canvas().software().build().map_err(|e| e.to_string())?,
        };
        canvas.set_blend_mode(BlendMode::Blend);
        Ok(PaintCanvas { cache: PaintCache::default(), canvas })
    }

    /// A painter over this canvas, with its cache.
    pub fn painter(&mut self) -> SdlPainter<'_> {
        self.canvas.set_blend_mode(BlendMode::Blend);
        SdlPainter { canvas: &mut self.canvas, cache: &mut self.cache }
    }

    pub fn clear(&mut self, (r, g, b): Rgb) {
        self.canvas.set_draw_color(Color::RGB(r, g, b));
        self.canvas.clear();
    }

    pub fn present(&mut self) {
        self.canvas.present();
    }

    pub fn window(&self) -> &SdlWindow {
        self.canvas.window()
    }

    pub fn window_mut(&mut self) -> &mut SdlWindow {
        self.canvas.window_mut()
    }

    /// The SDL renderer in use, such as `opengl` or `software`.
    pub fn renderer_name(&self) -> String {
        self.canvas.info().name.to_string()
    }
}

impl Drop for PaintCanvas {
    fn drop(&mut self) {
        // SAFETY: every cached texture was made on `self.canvas` (only
        // `painter()` pairs them), which is still alive here.
        unsafe { self.cache.destroy_all() };
    }
}

/// Rendered strings and icons, kept as textures on one canvas (owned by a
/// [`PaintCanvas`]). Each kind is emptied when it reaches
/// [`PAINT_CACHE_LIMIT`] entries.
#[derive(Default)]
struct PaintCache {
    text: HashMap<(usize, u32, String, Rgb), Texture>,
    icons: HashMap<(String, u32, Rgb), Texture>,
}

impl PaintCache {
    /// Destroy every texture.
    ///
    /// # Safety
    /// The canvas the textures were created on must still be alive.
    unsafe fn destroy_all(&mut self) {
        let text = self.text.drain().map(|(_, t)| t);
        for t in text.chain(self.icons.drain().map(|(_, t)| t)) {
            // SAFETY: the caller guarantees the canvas is alive; the
            // texture is not used again.
            unsafe { t.destroy() };
        }
    }

    /// Empty `map` if it is full.
    ///
    /// # Safety
    /// The canvas the textures were created on must still be alive.
    unsafe fn make_room<K>(map: &mut HashMap<K, Texture>) {
        if map.len() >= PAINT_CACHE_LIMIT {
            for (_, t) in map.drain() {
                // SAFETY: as the caller guarantees; not used again.
                unsafe { t.destroy() };
            }
        }
    }
}

/// A [`Painter`] over an SDL canvas, in window pixels with alpha blending.
/// Made by [`PaintCanvas::painter`], so its cache always matches its canvas.
pub struct SdlPainter<'a> {
    canvas: &'a mut Canvas<SdlWindow>,
    cache: &'a mut PaintCache,
}

impl SdlPainter<'_> {
    fn colour(&mut self, (r, g, b): Rgb) {
        self.canvas.set_draw_color(Color::RGB(r, g, b));
    }

    fn fill_spans(&mut self, spans: &[(i32, i32, i32, i32)], rgb: Rgb) {
        let rects: Vec<SdlRect> = spans
            .iter()
            .filter(|s| s.2 > 0 && s.3 > 0)
            .map(|&(x, y, w, h)| SdlRect::new(x, y, w as u32, h as u32))
            .collect();
        if rects.is_empty() {
            return;
        }
        self.colour(rgb);
        let _ = self.canvas.fill_rects(&rects);
    }

    fn rgba_texture(&mut self, w: u32, h: u32, rgba: &[u8]) -> Option<Texture> {
        let mut t = self.canvas.create_texture_static(PixelFormatEnum::RGBA32, w, h).ok()?;
        if t.update(None, rgba, w as usize * 4).is_err() {
            // SAFETY: the canvas is alive and the texture is not used again.
            unsafe { t.destroy() };
            return None;
        }
        t.set_blend_mode(BlendMode::Blend);
        Some(t)
    }
}

impl Painter for SdlPainter<'_> {
    fn fill_rect(&mut self, r: RectI, rgb: Rgb) {
        self.fill_spans(&[r], rgb);
    }

    fn fill_round_rect(&mut self, r: RectI, radius: i32, rgb: Rgb) {
        let spans = merge_rows(r.1, (0..r.3.max(0)).map(|row| vec![row_span(r, radius, row)]));
        self.fill_spans(&spans, rgb);
    }

    fn outline_rect(&mut self, r: RectI, radius: i32, width: i32, rgb: Rgb) {
        let spans = merge_rows(r.1, outline_rows(r, radius, width));
        self.fill_spans(&spans, rgb);
    }

    fn line(&mut self, from: (i32, i32), to: (i32, i32), rgb: Rgb) {
        self.colour(rgb);
        // SDL draws both endpoints, as pygame does.
        let _ = self.canvas.draw_line(from, to);
    }

    fn draw_text(&mut self, font: &Font, text: &str, at: (i32, i32), rgb: Rgb) {
        if text.is_empty() {
            return;
        }
        let (id, size) = font.cache_key();
        let key = (id, size, text.to_string(), rgb);
        if !self.cache.text.contains_key(&key) {
            let (w, h, rgba) = font.render(text, rgb);
            if w == 0 || h == 0 {
                return;
            }
            let Some(t) = self.rgba_texture(w, h, &rgba) else {
                return;
            };
            // SAFETY: the cache belongs to self.canvas, borrowed and alive.
            unsafe { PaintCache::make_room(&mut self.cache.text) };
            self.cache.text.insert(key.clone(), t);
        }
        if let Some(t) = self.cache.text.get(&key) {
            blit(self.canvas, t, at);
        }
    }

    fn draw_icon(&mut self, icon: &Icon, r: RectI, rgb: Rgb) {
        let side = r.2.min(r.3);
        if side <= 0 {
            return;
        }
        let at = (r.0 + (r.2 - side) / 2, r.1 + (r.3 - side) / 2);
        let key = (format!("{icon:?}"), side as u32, rgb);
        if !self.cache.icons.contains_key(&key) {
            let pixmap = icons::render(icon, side as u32, rgb);
            // tiny-skia is premultiplied; SDL's Blend mode wants straight alpha.
            let rgba: Vec<u8> = pixmap
                .pixels()
                .iter()
                .flat_map(|p| {
                    let c = p.demultiply();
                    [c.red(), c.green(), c.blue(), c.alpha()]
                })
                .collect();
            let Some(t) = self.rgba_texture(pixmap.width(), pixmap.height(), &rgba) else {
                return;
            };
            // SAFETY: the cache belongs to self.canvas, borrowed and alive.
            unsafe { PaintCache::make_room(&mut self.cache.icons) };
            self.cache.icons.insert(key.clone(), t);
        }
        if let Some(t) = self.cache.icons.get(&key) {
            blit(self.canvas, t, at);
        }
    }
}

/// Copy a texture at its own size.
fn blit(canvas: &mut Canvas<SdlWindow>, texture: &Texture, at: (i32, i32)) {
    let q = texture.query();
    let _ = canvas.copy(texture, None, SdlRect::new(at.0, at.1, q.width, q.height));
}

/// How far a rounded corner of `radius` cuts into the row `edge` rows from
/// the top or bottom: the chord of a circle through the row's pixel centre.
fn corner_inset(radius: i32, edge: i32) -> i32 {
    if edge >= radius {
        return 0;
    }
    let r = radius as f32;
    let dy = r - (edge as f32 + 0.5);
    (r - (r * r - dy * dy).max(0.0).sqrt()).round() as i32
}

/// The radius actually drawn: no more than half the shorter side, as pygame.
fn clamp_radius(r: RectI, radius: i32) -> i32 {
    radius.min(r.2 / 2).min(r.3 / 2).max(0)
}

/// The filled span `(x, width)` of a rounded rect on `row` (0 = top row).
fn row_span(r: RectI, radius: i32, row: i32) -> (i32, i32) {
    let radius = clamp_radius(r, radius);
    let edge = row.min(r.3 - 1 - row);
    let inset = corner_inset(radius, edge);
    (r.0 + inset, r.2 - 2 * inset)
}

/// Per row of `r`, the spans of a `width`-thick rounded outline.
fn outline_rows(r: RectI, radius: i32, width: i32) -> Vec<Vec<(i32, i32)>> {
    let width = width.max(1);
    let inner = (r.0 + width, r.1 + width, r.2 - 2 * width, r.3 - 2 * width);
    let inner_radius = (clamp_radius(r, radius) - width).max(0);
    (0..r.3.max(0))
        .map(|row| {
            let (ox, ow) = row_span(r, radius, row);
            let inner_row = row - width;
            if inner.2 <= 0 || inner.3 <= 0 || inner_row < 0 || inner_row >= inner.3 {
                return vec![(ox, ow)];
            }
            let (ix, iw) = row_span(inner, inner_radius, inner_row);
            vec![(ox, ix - ox), (ix + iw, ox + ow - (ix + iw))]
        })
        .collect()
}

/// Turn per-row spans into rects, merging runs of identical rows.
fn merge_rows(top: i32, rows: impl IntoIterator<Item = Vec<(i32, i32)>>) -> Vec<RectI> {
    let mut out: Vec<RectI> = Vec::new();
    let mut previous: Option<(Vec<(i32, i32)>, usize)> = None;
    for (i, spans) in rows.into_iter().enumerate() {
        let y = top + i as i32;
        if let Some((prev, first)) = &previous {
            if *prev == spans {
                for rect in &mut out[*first..] {
                    rect.3 += 1;
                }
                continue;
            }
        }
        let first = out.len();
        out.extend(spans.iter().map(|&(x, w)| (x, y, w, 1)));
        previous = Some((spans, first));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_steps_values() {
        assert_eq!(
            (downscale_steps(1.0), downscale_steps(0.5), downscale_steps(0.4), downscale_steps(0.2)),
            (0, 0, 1, 2)
        );
    }

    #[test]
    fn downscale_steps_degenerate_scales() {
        assert_eq!(downscale_steps(0.0), 0);
        assert_eq!(downscale_steps(-1.0), 0);
        assert_eq!(downscale_steps(f32::NAN), 0);
        assert_eq!(downscale_steps(2.0), 0);
        assert_eq!(downscale_steps(0.25), 1);
        assert_eq!(downscale_steps(1e-30), MAX_HALVINGS);
    }

    #[test]
    fn rounded_corners_trim_two_then_one_pixel_at_radius_4() {
        let r = (10, 20, 30, 20);
        let spans: Vec<_> = (0..r.3).map(|row| row_span(r, 4, row)).collect();
        assert_eq!(spans[0], (12, 26));
        assert_eq!(spans[1], (11, 28));
        assert_eq!(spans[2], (10, 30));
        assert_eq!(spans[19], (12, 26));
        assert_eq!(spans[18], (11, 28));
    }

    #[test]
    fn a_zero_radius_is_a_plain_rect() {
        let r = (0, 0, 8, 5);
        assert_eq!(merge_rows(0, (0..5).map(|row| vec![row_span(r, 0, row)])), vec![(0, 0, 8, 5)]);
    }

    #[test]
    fn filled_round_rect_merges_its_middle_rows() {
        let r = (10, 20, 30, 20);
        let rects = merge_rows(r.1, (0..r.3).map(|row| vec![row_span(r, 4, row)]));
        // Two trimmed rows at each end, one full block between.
        assert_eq!(
            rects,
            vec![
                (12, 20, 26, 1),
                (11, 21, 28, 1),
                (10, 22, 30, 16),
                (11, 38, 28, 1),
                (12, 39, 26, 1)
            ]
        );
    }

    #[test]
    fn a_one_pixel_outline_covers_only_the_border() {
        let r = (0, 0, 10, 6);
        let rows = outline_rows(r, 0, 1);
        assert_eq!(rows[0], vec![(0, 10)]);
        assert_eq!(rows[1], vec![(0, 1), (9, 1)]);
        assert_eq!(rows[5], vec![(0, 10)]);
        let covered: i32 = rows.iter().flatten().map(|s| s.1).sum();
        assert_eq!(covered, 10 * 6 - 8 * 4);
    }

    #[test]
    fn a_rounded_outline_follows_the_corner() {
        let r = (0, 0, 30, 20);
        let rows = outline_rows(r, 4, 1);
        assert_eq!(rows[0], vec![(2, 26)]);
        // Row 1 meets the inner rect's (radius 3) top row.
        let (ix, iw) = row_span((1, 1, 28, 18), 3, 0);
        assert_eq!(rows[1], vec![(1, ix - 1), (ix + iw, 29 - (ix + iw))]);
        assert!(rows[1].iter().all(|s| s.1 > 0));
    }

    fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect { x, y, w, h }
    }

    fn span(x: usize, y: usize, w: usize, h: usize, start: usize, end: usize) -> UploadSpan {
        UploadSpan { x, y, w, h, start, end }
    }

    #[test]
    fn upload_span_covers_rows_a_stride_apart() {
        // 10x8 frame; a 3x2 rect at (4, 5): rows start at 54 and 64.
        assert_eq!(upload_span(rect(4, 5, 3, 2), 10, 8, (10, 8)), Some(span(4, 5, 3, 2, 54, 67)));
        assert_eq!(upload_span(rect(0, 0, 10, 8), 10, 8, (10, 8)), Some(span(0, 0, 10, 8, 0, 80)));
        assert_eq!(upload_span(rect(9, 7, 1, 1), 10, 8, (10, 8)), Some(span(9, 7, 1, 1, 79, 80)));
    }

    #[test]
    fn upload_span_clips_rects_running_off_the_frame() {
        assert_eq!(upload_span(rect(8, 6, 5, 5), 10, 8, (10, 8)), Some(span(8, 6, 2, 2, 68, 80)));
        assert_eq!(
            upload_span(rect(0, 0, u16::MAX, u16::MAX), 10, 8, (10, 8)),
            Some(span(0, 0, 10, 8, 0, 80))
        );
    }

    #[test]
    fn upload_span_drops_rects_outside_or_empty() {
        assert_eq!(upload_span(rect(10, 0, 1, 1), 10, 8, (10, 8)), None);
        assert_eq!(upload_span(rect(0, 8, 1, 1), 10, 8, (10, 8)), None);
        assert_eq!(upload_span(rect(u16::MAX, u16::MAX, 5, 5), 10, 8, (10, 8)), None);
        assert_eq!(upload_span(rect(2, 2, 0, 3), 10, 8, (10, 8)), None);
        assert_eq!(upload_span(rect(2, 2, 3, 0), 10, 8, (10, 8)), None);
        assert_eq!(upload_span(rect(0, 0, 1, 1), 0, 0, (10, 8)), None);
    }

    #[test]
    fn upload_span_also_clips_to_a_smaller_texture() {
        // The stride stays the framebuffer's width.
        assert_eq!(upload_span(rect(0, 0, 10, 8), 10, 8, (4, 3)), Some(span(0, 0, 4, 3, 0, 24)));
        assert_eq!(upload_span(rect(5, 0, 2, 2), 10, 8, (4, 3)), None);
    }

    #[test]
    fn many_or_large_dirty_lists_coalesce() {
        assert!(!coalesce(&[], 10, 8));
        assert!(!coalesce(&[], 0, 0));
        assert!(!coalesce(&[rect(0, 0, 5, 8)], 10, 8));
        assert!(coalesce(&[rect(0, 0, 5, 8), rect(5, 0, 5, 8)], 10, 8));
        assert!(coalesce(&[rect(0, 0, 10, 8)], 10, 8));
        let small = vec![rect(0, 0, 1, 1); COALESCE_RECTS];
        assert!(!coalesce(&small, 1920, 1080));
        let many = vec![rect(0, 0, 1, 1); COALESCE_RECTS + 1];
        assert!(coalesce(&many, 1920, 1080));
    }

    #[test]
    fn as_bytes_is_native_endian_xrgb() {
        let px = [0x00112233u32];
        assert_eq!(as_bytes(&px), 0x00112233u32.to_ne_bytes());
    }
}
