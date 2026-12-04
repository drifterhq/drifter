use crate::geom::{Rect, Vec2};
use crate::image::Image;
use crate::paint::Canvas;

pub const WINDOW_RING: f64 = 2.0;
pub const VIEW_RING: f64 = 4.0;
const LEAST: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub pad: f64,
    pub radius: f64,
    pub back: [u8; 3],
    pub back_alpha: f64,
    pub rim: [u8; 3],
    pub rim_alpha: f64,
    pub ink: [u8; 3],
    pub accent: [u8; 3],
}

impl Look {
    pub fn themed(p: &crate::theme::Palette, accent: [u8; 3]) -> Look {
        Look {
            pad: 12.0,
            radius: 18.0,
            back: p.back,
            back_alpha: 0.90,
            rim: p.ink,
            rim_alpha: 0.10,
            ink: p.ink,
            accent,
        }
    }

    pub fn layout(&self, screen: Vec2, world: Vec2) -> Layout {
        let most = Vec2::new((screen.x * 0.22).clamp(200.0, 380.0), (screen.y * 0.28).clamp(140.0, 300.0));
        let world = world.max(Vec2::splat(1.0));
        let scale = (most.x / world.x).min(most.y / world.y);
        let area = (world * scale).round().max(Vec2::splat(LEAST));
        let size = area + Vec2::splat(self.pad * 2.0);
        let card = Rect::new(((screen - size) / 2.0).round(), size);
        Layout {
            card,
            area: Rect::new(card.origin + Vec2::splat(self.pad), area),
            scale,
        }
    }

    pub fn paint(&self, size: Vec2) -> Image {
        let mut canvas = Canvas::new(size.x.round() as u32, size.y.round() as u32);
        let all = Rect::new(Vec2::ZERO, size);
        canvas.round_rect(all, self.radius, self.back, self.back_alpha);
        canvas.ring(all, self.radius, 1.0, self.rim, self.rim_alpha);
        canvas.image
    }

    pub fn window_ring(&self) -> Image {
        ring_patch(WINDOW_RING, 1.0, self.ink, 0.92)
    }

    pub fn view_ring(&self) -> Image {
        ring_patch(VIEW_RING, 2.0, self.accent, 1.0)
    }
}

impl Default for Look {
    fn default() -> Self {
        Look::themed(&crate::theme::DARK, [10, 132, 255])
    }
}

fn ring_patch(corner: f64, width: f64, color: [u8; 3], alpha: f64) -> Image {
    let side = 2.0 * corner + 1.0;
    let mut canvas = Canvas::new(side as u32, side as u32);
    canvas.ring(Rect::new(Vec2::ZERO, Vec2::splat(side)), corner, width, color, alpha);
    canvas.image
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub card: Rect,
    pub area: Rect,
    pub scale: f64,
}

impl Layout {
    pub fn place(&self, world: Rect) -> Option<Rect> {
        let size = (world.size * self.scale).max(Vec2::splat(LEAST));
        let origin = self.area.origin + world.center() * self.scale - size / 2.0;
        let low = origin.max(self.area.origin).round();
        let high = (origin + size).min(self.area.max()).round();
        (high.x - low.x >= 2.0 && high.y - low.y >= 2.0).then(|| Rect::new(low, high - low))
    }
}

pub fn ring_slices(rect: Rect, corner: f64) -> Vec<(Rect, Rect)> {
    let middle = Rect::new(Vec2::splat(corner.ceil()), Vec2::splat(1.0));
    crate::window::round_slices(rect, corner, corner)
        .into_iter()
        .filter(|(source, _)| *source != middle)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Vec2 = Vec2::new(1920.0, 1080.0);
    const WORLD: Vec2 = Vec2::new(7680.0, 6480.0);

    fn alpha(image: &Image, x: u32, y: u32) -> u8 {
        image.rgba[((y * image.width + x) * 4 + 3) as usize]
    }

    #[test]
    fn the_card_sits_in_the_middle_with_the_shape_of_the_workspace() {
        let look = Look::default();
        let layout = look.layout(SCREEN, WORLD);
        assert!((layout.card.center().x - SCREEN.x / 2.0).abs() <= 0.5);
        assert!((layout.card.center().y - SCREEN.y / 2.0).abs() <= 0.5);
        assert_eq!(layout.area.origin, layout.card.origin + Vec2::splat(look.pad));
        assert_eq!(layout.card.size, layout.area.size + Vec2::splat(look.pad * 2.0));
        let shape = layout.area.size.x / layout.area.size.y;
        assert!((shape - WORLD.x / WORLD.y).abs() < 0.01, "{shape}");
        assert!(layout.area.size.x <= 380.0 && layout.area.size.y <= 300.0);
        let wide = look.layout(SCREEN, Vec2::new(19200.0, 1080.0));
        assert!(wide.area.size.x <= 380.0 && wide.area.size.y >= LEAST);
    }

    #[test]
    fn a_window_and_the_view_land_at_their_exact_places() {
        let layout = Look::default().layout(SCREEN, WORLD);
        assert_eq!(layout.place(Rect::new(Vec2::ZERO, WORLD)), Some(layout.area));
        let view = layout.place(Rect::from_center(WORLD / 2.0, SCREEN)).unwrap();
        assert!((view.center().x - layout.area.center().x).abs() <= 1.0);
        assert!((view.center().y - layout.area.center().y).abs() <= 1.0);
        assert!((view.size.x - SCREEN.x * layout.scale).abs() <= 1.0);
        assert!((view.size.y - SCREEN.y * layout.scale).abs() <= 1.0);
        let corner = layout.place(Rect::new(WORLD - SCREEN, SCREEN)).unwrap();
        assert_eq!(corner.max(), layout.area.max());
        let left = layout.place(Rect::new(Vec2::new(0.0, 2000.0), SCREEN)).unwrap();
        let right = layout.place(Rect::new(Vec2::new(3840.0, 2000.0), SCREEN)).unwrap();
        assert!((right.origin.x - left.origin.x - 3840.0 * layout.scale).abs() <= 1.0);
        assert_eq!(left.origin.y, right.origin.y);
    }

    #[test]
    fn a_view_wider_than_the_workspace_stops_at_the_card_and_a_tiny_window_still_shows() {
        let layout = Look::default().layout(SCREEN, WORLD);
        let all = layout.place(Rect::from_center(WORLD / 2.0, WORLD * 3.0));
        assert_eq!(all, Some(layout.area));
        let tiny = layout.place(Rect::new(Vec2::new(3000.0, 3000.0), Vec2::new(20.0, 20.0))).unwrap();
        assert!(tiny.size.x >= LEAST - 1.0 && tiny.size.y >= LEAST - 1.0);
        assert_eq!(layout.place(Rect::new(WORLD * 2.0, SCREEN)), None);
    }

    #[test]
    fn an_outline_is_eight_pieces_around_an_empty_middle() {
        let rect = Rect::new(Vec2::new(100.0, 50.0), Vec2::new(40.0, 24.0));
        let slices = ring_slices(rect, VIEW_RING);
        assert_eq!(slices.len(), 8);
        let inner = Rect::new(rect.origin + Vec2::splat(VIEW_RING), rect.size - Vec2::splat(VIEW_RING * 2.0));
        assert!(slices.iter().all(|(_, target)| !target.contains(inner.center())));
        let low = slices.iter().map(|(_, target)| target.origin).reduce(Vec2::min).unwrap();
        let high = slices.iter().map(|(_, target)| target.max()).reduce(Vec2::max).unwrap();
        assert_eq!((low, high), (rect.origin, rect.max()));
        assert_eq!(ring_slices(Rect::new(Vec2::ZERO, Vec2::new(4.0, 4.0)), WINDOW_RING).len(), 4);
    }

    #[test]
    fn the_card_is_round_and_the_outlines_are_hollow() {
        let look = Look::default();
        let card = look.paint(Vec2::new(300.0, 250.0));
        assert_eq!((card.width, card.height), (300, 250));
        assert_eq!(alpha(&card, 0, 0), 0);
        assert!(alpha(&card, 150, 125) > 200);
        for (ring, corner) in [(look.window_ring(), WINDOW_RING), (look.view_ring(), VIEW_RING)] {
            let side = (2.0 * corner + 1.0) as u32;
            assert_eq!((ring.width, ring.height), (side, side));
            assert_eq!(alpha(&ring, side / 2, side / 2), 0);
            assert!(alpha(&ring, side / 2, 0) > 200);
            assert!(alpha(&ring, 0, side / 2) > 200);
            assert!(alpha(&ring, 0, 0) < 128);
        }
    }
}
