use super::heads::turn;
use super::*;
use crate::paint::{Finish, Recipe, Toned};
use drifter_core::grade::Look;
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::gles::{GlesTexProgram, Uniform, UniformName, UniformType, UniformValue};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

pub(super) struct Grades {
    tone: GlesTexProgram,
    pq: GlesTexProgram,
    cube: GlesTexProgram,
    refused: Vec<String>,
}

fn matrix(cells: [f32; 9]) -> UniformValue {
    UniformValue::Matrix3x3 { matrices: vec![cells], transpose: false }
}

impl State {
    fn grades(&mut self) -> Option<&Grades> {
        if self.grades.is_none() {
            let made = match &mut self.renderer {
                Painter::Gles(gles) => {
                    let tone = gles.compile_custom_texture_shader(
                        drifter_core::grade::tone_source(),
                        &[
                            UniformName::new("kind", UniformType::_1f),
                            UniformName::new("power", UniformType::_1f),
                            UniformName::new("gamut", UniformType::Matrix3x3),
                            UniformName::new("gain", UniformType::_1f),
                            UniformName::new("shoulder", UniformType::_3f),
                        ],
                    );
                    let pq = gles.compile_custom_texture_shader(
                        drifter_core::grade::pq_source(),
                        &[
                            UniformName::new("gamut", UniformType::Matrix3x3),
                            UniformName::new("white", UniformType::_1f),
                            UniformName::new("most", UniformType::_1f),
                            UniformName::new("steps", UniformType::_1f),
                        ],
                    );
                    let cube = gles.compile_custom_texture_shader(
                        drifter_core::grade::cube_source(),
                        &[
                            UniformName::new("cube", UniformType::_1i),
                            UniformName::new("cells", UniformType::_1f),
                            UniformName::new("steps", UniformType::_1f),
                        ],
                    );
                    match (tone, pq, cube) {
                        (Ok(tone), Ok(pq), Ok(cube)) => Some(Grades { tone, pq, cube, refused: Vec::new() }),
                        (tone, pq, cube) => {
                            for error in [tone.err(), pq.err(), cube.err()].into_iter().flatten() {
                                log!("drifter: a color shader does not compile: {error}");
                            }
                            None
                        }
                    }
                }
                Painter::Pixman(_) => None,
            };
            self.grades = Some(made);
        }
        self.grades.as_ref().and_then(|made| made.as_ref())
    }

    fn refused(&self, index: usize) -> bool {
        let name = &self.heads[index].name;
        matches!(&self.grades, Some(Some(grades)) if grades.refused.contains(name))
    }

    pub(super) fn drop_broken(&mut self) {
        for index in 0..self.heads.len() {
            let broken = self.heads[index].finish.as_mut().and_then(|finish| finish.broken.take());
            let Some(error) = broken else {
                continue;
            };
            let name = self.heads[index].name.clone();
            log!("drifter: the color pass on {name} failed and is now off: {error}");
            self.finish_none(index);
            self.heads[index].warmth = None;
            if let Some(Some(grades)) = self.grades.as_mut() {
                grades.refused.push(name);
            }
        }
    }

    fn room(&self) -> f64 {
        self.heads
            .get(self.at)
            .and_then(|head| head.finish.as_ref())
            .map_or(1.0, |finish| finish.room)
    }

    fn tone_recipe(&mut self, look: &Look) -> Option<Recipe> {
        let tone = look.tone(self.room())?;
        let program = self.grades()?.tone.clone();
        Some(Recipe {
            program,
            uniforms: vec![
                Uniform::new("kind", tone.kind),
                Uniform::new("power", tone.power),
                Uniform::new("gamut", matrix(tone.gamut)),
                Uniform::new("gain", tone.gain),
                Uniform::new("shoulder", tone.shoulder),
            ],
            cube: None,
        })
    }

    pub(super) fn tones_of(&mut self, root: &WlSurface) -> Vec<(Id, Recipe)> {
        use smithay::wayland::compositor::{TraversalAction, with_surface_tree_downward};
        if !self.wayland.extras.looks.worn {
            return Vec::new();
        }
        let mut worn = Vec::new();
        with_surface_tree_downward(
            root,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |surface, states, _| {
                if let Some(look) = states.cached_state.get::<crate::color_management::Worn>().current().look {
                    worn.push((Id::from_wayland_resource(surface), look));
                }
            },
            |_, _, _| true,
        );
        worn.into_iter()
            .filter_map(|(id, look)| Some((id, self.tone_recipe(&look)?)))
            .collect()
    }

    pub fn looks_owed(&mut self) {
        self.handle.insert_idle(|state| {
            state.tell_looks();
            if let Some(display) = state.display.as_mut() {
                let _ = display.flush_clients();
            }
        });
    }

    pub fn screen_look(&self, output: &smithay::output::Output) -> Option<Look> {
        let head = self.heads.iter().find(|head| &head.output == output)?;
        Some(drifter_core::grade::screen_look(head.lit))
    }

    pub fn preferred_look(&self, _surface: &WlSurface) -> Look {
        let lit = self
            .heads
            .iter()
            .filter_map(|head| head.lit)
            .max_by(|a, b| a.1.total_cmp(&b.1));
        drifter_core::grade::screen_look(lit)
    }

    pub(super) fn finish_pq(
        &mut self,
        index: usize,
        white: [f64; 3],
        sdr: f64,
        most: f64,
    ) -> Result<(), String> {
        if self.refused(index) {
            return Err("the color pass failed before on this screen".to_string());
        }
        let program = self.grades().ok_or("the color shaders are not ready")?.pq.clone();
        let head = &self.heads[index];
        let source = OutputModeSource::Static {
            size: head.mode.size,
            scale: Scale::from(1.0),
            transform: turn(head.rotate, head.flip),
        };
        let deep = match (&self.gbm, &mut self.heads[index].compositor) {
            (Some(gbm), compositor) => compositor.deepen(gbm, &self.render_formats, true),
            _ => false,
        };
        let recipe = Recipe {
            program,
            uniforms: vec![
                Uniform::new("gamut", matrix(drifter_core::grade::to_bt2020(white))),
                Uniform::new("white", (sdr / 10_000.0) as f32),
                Uniform::new("most", (most / 10_000.0) as f32),
                Uniform::new("steps", if deep { 1023.0f32 } else { 255.0f32 }),
            ],
            cube: None,
        };
        let finish = match Finish::new(&mut self.renderer, source, true, recipe, most / sdr) {
            Ok(finish) => finish,
            Err(error) => {
                if let Some(gbm) = &self.gbm {
                    self.heads[index].compositor.deepen(gbm, &self.render_formats, false);
                }
                self.heads[index].compositor.reset_buffers();
                return Err(error);
            }
        };
        let head = &mut self.heads[index];
        head.finish = Some(finish);
        head.lit = Some((sdr, most));
        head.cube = None;
        head.compositor.reset_buffers();
        Ok(())
    }

    pub(super) fn finish_cube(&mut self, index: usize, path: &str, cells: usize, atlas: &[u8]) -> Result<(), String> {
        use smithay::backend::renderer::ImportMem;
        if self.refused(index) {
            return Err("the color pass failed before on this screen".to_string());
        }
        let program = self.grades().ok_or("the color shaders are not ready")?.cube.clone();
        let Painter::Gles(gles) = &mut self.renderer else {
            return Err("the software renderer has no color pass".to_string());
        };
        let cube = gles
            .import_memory(atlas, DrmFourcc::Abgr8888, ((cells * cells) as i32, cells as i32).into(), false)
            .map_err(|e| format!("the color table does not load: {e}"))?;
        let head = &self.heads[index];
        let source = OutputModeSource::Static {
            size: head.mode.size,
            scale: Scale::from(1.0),
            transform: turn(head.rotate, head.flip),
        };
        let recipe = Recipe {
            program,
            uniforms: vec![
                Uniform::new("cube", 1i32),
                Uniform::new("cells", cells as f32),
                Uniform::new("steps", 255.0f32),
            ],
            cube: Some(cube),
        };
        let finish = Finish::new(&mut self.renderer, source, false, recipe, 1.0)?;
        let head = &mut self.heads[index];
        head.finish = Some(finish);
        head.lit = None;
        head.cube = Some(path.to_string());
        head.compositor.reset_buffers();
        Ok(())
    }

    pub(super) fn finish_none(&mut self, index: usize) {
        let head = &mut self.heads[index];
        if head.finish.take().is_none() {
            return;
        }
        head.lit = None;
        head.cube = None;
        if let Some(gbm) = &self.gbm {
            head.compositor.deepen(gbm, &self.render_formats, false);
        }
        head.compositor.reset_buffers();
    }

    pub(super) fn cube_wanted(&mut self, index: usize, path: String, profile: drifter_core::color::Profile) {
        if self.refused(index) {
            return;
        }
        let name = self.heads[index].name.clone();
        self.background("color table", move || {
            let cells = drifter_core::color::CUBE;
            let atlas = profile.atlas(cells);
            move |state: &mut State| {
                let Some(index) = state.heads.iter().position(|head| head.name == name) else {
                    return;
                };
                let still = state.heads[index]
                    .warmth
                    .as_ref()
                    .is_some_and(|(_, chosen, hdr)| chosen.as_deref() == Some(path.as_str()) && hdr.is_none());
                if !still {
                    return;
                }
                let made = match atlas {
                    Some(atlas) => state.finish_cube(index, &path, cells, &atlas),
                    None => Err("the profile has no usable table".to_string()),
                };
                match made {
                    Ok(()) => log!("drifter: {name} uses the lookup table of its color profile"),
                    Err(error) => log!("drifter: the color profile for {name} was not used in full: {error}"),
                }
                state.looks_changed();
                state.kick_now();
            }
        });
    }
}

pub(super) fn toned<E>(piece: E, tones: &[(Id, Recipe)]) -> Result<Toned<E>, E>
where
    E: smithay::backend::renderer::element::Element,
{
    match tones.iter().find(|(id, _)| id == piece.id()) {
        Some((_, recipe)) => Ok(Toned::new(piece, recipe.clone())),
        None => Err(piece),
    }
}
