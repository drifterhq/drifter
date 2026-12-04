use super::fade::{Layer, Shadow};
use super::*;

const MAP_LINGER: Duration = Duration::from_secs(2);
const MAP_SLOP: f64 = 12.0;

pub(super) struct MapArt {
    look: drifter_core::map::Look,
    size: Vec2,
    density: u32,
    card: TextureBuffer<Tex>,
    window: TextureBuffer<Tex>,
    view: TextureBuffer<Tex>,
}

impl State {
    pub(super) fn touch_map(&mut self) {
        if self.lock.is_some() || self.client_lock.is_some() {
            return;
        }
        self.map_until = Some(Instant::now() + MAP_LINGER);
        self.paint_map();
    }

    pub(super) fn drag_map(&mut self) {
        let from = *self.map_drag.get_or_insert(self.pointer);
        if self.map_until.is_some() || (self.pointer - from).length() >= MAP_SLOP {
            self.touch_map();
        }
    }

    pub(super) fn tend_map(&mut self, now: Instant) {
        let Some(until) = self.map_until else {
            return;
        };
        let held = self.modifier
            || self.fingers >= 3
            || matches!(self.grab, Grab::Move { .. })
            || self.overview_hold.is_some();
        if held {
            self.map_until = Some(now + MAP_LINGER);
        } else if now >= until {
            self.map_until = None;
        }
    }

    fn paint_map(&mut self) {
        let look = drifter_core::map::Look::themed(&self.palette, self.look.accent);
        let size = look.layout(self.screen, self.world).card.size;
        let density = self.density;
        if self
            .map_art
            .as_ref()
            .is_some_and(|art| art.look == look && art.size == size && art.density == density)
        {
            return;
        }
        let rings = std::sync::Arc::new(std::sync::Mutex::new(None));
        let painted = rings.clone();
        self.paint_in_lane(
            "map",
            |state| Some(&mut state.map_lane),
            |state| state.paint_map(),
            move || {
                *painted.lock().ok()? = Some((look.window_ring(), look.view_ring()));
                Some(look.paint(size))
            },
            move |state, card| {
                let Some((window, view)) = rings.lock().ok().and_then(|mut held| held.take()) else {
                    return;
                };
                let mut ring = |image: drifter_core::Image| upload(&mut state.renderer, Some(&image), "map ring").ok().flatten();
                let (Some(window), Some(view)) = (ring(window), ring(view)) else {
                    return;
                };
                state.map_art = Some(MapArt {
                    look,
                    size,
                    density,
                    card,
                    window,
                    view,
                });
            },
        );
    }

    pub(super) fn map_layers(&self) -> Option<(Vec<Layer>, Rect)> {
        self.map_until?;
        let art = self.map_art.as_ref()?;
        let layout = art.look.layout(self.screen, self.world);
        let mut layers = Vec::new();
        let mut outline = |patch: &TextureBuffer<Tex>, rect: Rect, corner: f64| {
            for (source, target) in drifter_core::map::ring_slices(rect, corner) {
                layers.push(Layer {
                    source: Some(source),
                    ..Layer::new(patch, target, Shadow::None)
                });
            }
        };
        if let Some(view) = layout.place(self.camera.visible_rect(self.screen)) {
            outline(&art.view, view, drifter_core::map::VIEW_RING);
        }
        let shown = self.windows.iter().rev().filter(|window| window.placed && !window.hidden && !window.going);
        for window in shown {
            if let Some(rect) = layout.place(self.chrome.layout(window.content).frame) {
                outline(&art.window, rect, drifter_core::map::WINDOW_RING);
            }
        }
        layers.push(Layer::new(&art.card, layout.card, Shadow::Modal(art.look.radius)));
        Some((layers, layout.card))
    }
}
