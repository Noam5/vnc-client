//! VNC client library. Later tasks declare their modules here.

pub mod app;
pub mod cli;
pub mod clipboard;
pub mod error;
pub mod input;
pub mod keysyms;
pub mod launcher;
pub mod log;
pub mod net;
pub mod protocol;
pub mod security;
pub mod session;
pub mod shortcuts;
pub mod store;
pub mod ui;

#[cfg(test)]
mod tests {
    #[test]
    fn bundled_sdl_has_x11_driver() {
        let drivers: Vec<&str> = sdl2::video::drivers().collect();
        assert!(drivers.contains(&"x11"), "drivers: {drivers:?}");
    }
}
