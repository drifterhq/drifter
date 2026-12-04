use std::path::PathBuf;

use drifter_core::map::{Look, VIEW_RING, WINDOW_RING};
use drifter_core::paint::Canvas;
use drifter_core::{Rect, Vec2};

fn main() {
    let folder = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&folder).expect("cannot make the folder");
    let screen = Vec2::new(1920.0, 1080.0);
    let world = Vec2::new(7680.0, 6480.0);
    let windows = [
        Rect::new(Vec2::new(300.0, 400.0), Vec2::new(1400.0, 900.0)),
        Rect::new(Vec2::new(2100.0, 1700.0), Vec2::new(1100.0, 760.0)),
        Rect::new(Vec2::new(2500.0, 2000.0), Vec2::new(900.0, 640.0)),
        Rect::new(Vec2::new(5200.0, 900.0), Vec2::new(1920.0, 1080.0)),
        Rect::new(Vec2::new(4300.0, 4200.0), Vec2::new(700.0, 1200.0)),
        Rect::new(Vec2::new(900.0, 4900.0), Vec2::new(1600.0, 1000.0)),
    ];
    for (name, palette) in [("map-dark.png", drifter_core::theme::DARK), ("map-light.png", drifter_core::theme::LIGHT)] {
        let image = drifter_core::paint::at_density(2, || {
            let look = Look::themed(&palette, [10, 132, 255]);
            let layout = look.layout(screen, world);
            let margin = Vec2::splat(40.0);
            let shift = margin - layout.card.origin;
            let size = layout.card.size + margin * 2.0;
            let mut canvas = Canvas::new(size.x as u32, size.y as u32);
            canvas.round_rect(Rect::new(Vec2::ZERO, size), 0.0, [70, 96, 128], 1.0);
            canvas.stamp(&look.paint(layout.card.size), margin, 1.0);
            for window in windows {
                if let Some(rect) = layout.place(window) {
                    canvas.ring(Rect::new(rect.origin + shift, rect.size), WINDOW_RING, 1.0, look.ink, 0.92);
                }
            }
            if let Some(view) = layout.place(Rect::from_center(Vec2::new(2700.0, 2200.0), screen)) {
                canvas.ring(Rect::new(view.origin + shift, view.size), VIEW_RING, 2.0, look.accent, 1.0);
            }
            canvas.image
        });
        let path = folder.join(name);
        drifter_core::image::save_png(&image, &path).expect("cannot write the picture");
        println!("{}  {} x {}", path.display(), image.width, image.height);
    }
}
