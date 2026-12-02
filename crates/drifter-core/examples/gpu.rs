use std::collections::HashMap;
use std::path::PathBuf;

use drifter_core::activity::gpu::Reader;
use drifter_core::activity::look::{Fonts, Look, Model, View};
use drifter_core::{Config, Font, Vec2};

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    let mut reader = Reader::start();
    let mut model = Model::default();
    for _ in 0..4 {
        model.gpus = reader.read();
        model.remember();
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    println!("{:#?}", model.gpus);
    if model.gpus.is_empty() {
        return;
    }
    let config = Config::load_from(&Config::config_path()).unwrap_or_default();
    let path = config.font_path();
    let fonts = (
        Font::find(path.clone(), 13.0).expect("a font"),
        Font::find(path.clone(), 11.5).expect("a font"),
        Font::find(path, 22.0).expect("a font"),
    );
    let fonts = Fonts { body: &fonts.0, small: &fonts.1, title: &fonts.2 };
    let look = Look::themed(&drifter_core::theme::DARK, [64, 128, 238]);
    model.view = View::Gpu;
    let mut image = look.paint(Vec2::new(1180.0, 700.0), &model, &fonts, &HashMap::new());
    image.straighten();
    let file = out.join("gpu-live.png");
    let made = std::fs::File::create(&file).expect("the file opens");
    let mut encoder = png::Encoder::new(made, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&image.rgba))
        .expect("the png writes");
    println!("{}", file.display());
}
