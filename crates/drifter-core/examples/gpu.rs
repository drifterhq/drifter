use std::collections::HashMap;
use std::path::PathBuf;

use drifter_core::activity::gpu::Reader;
use drifter_core::activity::look::{Fonts, Look, Model, View};
use drifter_core::{Config, Font, Vec2};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = PathBuf::from(args.get(1).cloned().unwrap_or_else(|| ".".into()));
    let mut reader = match args.get(2) {
        Some(root) => Reader::at(&PathBuf::from(root), &args.get(3).and_then(|ids| std::fs::read(ids).ok()).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default()),
        None => Reader::start(),
    };
    let name = args.get(4).cloned().unwrap_or_else(|| "gpu-live".into());
    let mut model = Model::default();
    for _ in 0..4 {
        let began = std::time::Instant::now();
        model.gpus = reader.read();
        println!("read took {:?}", began.elapsed());
        model.remember();
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    for gpu in &model.gpus {
        println!("== {} | {} | slot {} | load {:?} | memory {:?} | asleep {} | apps known {}", gpu.name, gpu.detail, gpu.slot, gpu.load, gpu.memory, gpu.asleep, gpu.apps_known);
        for gauge in &gpu.gauges {
            println!("   [{}] {} {} | {} | level {:?}", gauge.head, gauge.big, gauge.unit, gauge.note, gauge.level);
        }
        for user in &gpu.users {
            println!("   app {} {} load {:?} memory {:?} MB", user.pid, user.name, user.load, user.mem_mb);
        }
        for (label, value) in &gpu.facts {
            println!("   {label}: {value}");
        }
    }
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
    for at in 0..model.gpus.len() {
        model.gpu = at;
        let mut image = look.paint(Vec2::new(1180.0, 700.0), &model, &fonts, &HashMap::new());
        image.straighten();
        let file = out.join(match at {
            0 => format!("{name}.png"),
            _ => format!("{name}-{}.png", at + 1),
        });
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
}
