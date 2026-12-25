use glide_core::input;
use std::time::Duration;

fn main() {
    println!("screen_size = {:?}", input::screen_size());
    let targets = [(0.0, 0.0), (960.0, 540.0), (384.0, 117.6), (1536.0, 981.6), (100.0, 900.0), (1919.0, 1079.0)];
    for (x, y) in targets {
        input::mouse_move(x, y);
        std::thread::sleep(Duration::from_millis(80));
        println!("want ({x:.1},{y:.1}) -> got {:?}", input::cursor_pos());
    }
}
