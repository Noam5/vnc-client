//! Debug helper: save every icon at 64 px as PNG into the directory given.
use vnc_client::ui::icons::{render, Icon};
fn main() {
    let dir = std::env::args().nth(1).expect("output dir");
    let mut v = vec![("fullscreen", Icon::Fullscreen), ("windowed", Icon::Windowed), ("keyboard", Icon::Keyboard),
        ("refresh", Icon::Refresh), ("paste", Icon::Paste), ("disconnect", Icon::Disconnect), ("launcher", Icon::Launcher)];
    for b in [32u8, 16, 8] { v.push((["c8", "c16", "c32"][[8, 16, 32].iter().position(|x| *x == b).unwrap()], Icon::Colours(b))); }
    for s in ["single", "left", "right", "4480x1440+0+0"] { v.push((["single", "left", "right", "custom"][["single", "left", "right", "4480x1440+0+0"].iter().position(|x| *x == s).unwrap()], Icon::Screen(s.into()))); }
    for (name, icon) in v {
        render(&icon, 64, (255, 255, 255)).save_png(format!("{dir}/{name}.png")).unwrap();
    }
}
