use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use drifter_core::grade::{self, Gamut, Look, Transfer};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::color_management::v1::server::{
    wp_color_management_output_v1::{self, WpColorManagementOutputV1},
    wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
    wp_color_management_surface_v1::{self, WpColorManagementSurfaceV1},
    wp_color_manager_v1::{self, Feature, Primaries, RenderIntent, TransferFunction, WpColorManagerV1},
    wp_image_description_creator_icc_v1::{self, WpImageDescriptionCreatorIccV1},
    wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, Cause, WpImageDescriptionV1},
};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
};
use smithay::wayland::compositor::{Cacheable, with_states};

use crate::render::State;

const CURVES: [(TransferFunction, Transfer); 7] = [
    (TransferFunction::Srgb, Transfer::Srgb),
    (TransferFunction::Gamma22, Transfer::Power(2.2)),
    (TransferFunction::Bt1886, Transfer::Power(2.4)),
    (TransferFunction::Gamma28, Transfer::Power(2.8)),
    (TransferFunction::ExtLinear, Transfer::Linear),
    (TransferFunction::St2084Pq, Transfer::Pq),
    (TransferFunction::Hlg, Transfer::Hlg),
];

const GAMUTS: [(Primaries, Gamut); 10] = [
    (Primaries::Srgb, grade::SRGB),
    (Primaries::PalM, grade::PAL_M),
    (Primaries::Pal, grade::PAL),
    (Primaries::Ntsc, grade::NTSC),
    (Primaries::GenericFilm, grade::FILM),
    (Primaries::Bt2020, grade::BT2020),
    (Primaries::Cie1931Xyz, grade::XYZ),
    (Primaries::DciP3, grade::DCI_P3),
    (Primaries::DisplayP3, grade::DISPLAY_P3),
    (Primaries::AdobeRgb, grade::ADOBE_RGB),
];

const FEATURES: [Feature; 7] = [
    Feature::Parametric,
    Feature::SetPrimaries,
    Feature::SetTfPower,
    Feature::SetLuminances,
    Feature::SetMasteringDisplayPrimaries,
    Feature::ExtendedTargetVolume,
    Feature::WindowsScrgb,
];

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Worn {
    pub look: Option<Look>,
}

impl Cacheable for Worn {
    fn commit(&mut self, _handle: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _handle: &DisplayHandle) {
        *into = self;
    }
}

#[derive(Default)]
struct Held(AtomicBool);

pub struct Described {
    look: Option<Look>,
    open: bool,
}

#[derive(Default)]
pub struct Params {
    curve: Option<Transfer>,
    gamut: Option<Gamut>,
    lights: Option<(f64, f64, f64)>,
    target: Option<Gamut>,
    target_light: Option<(f64, f64)>,
    max_cll: Option<f64>,
    max_fall: Option<f64>,
}

#[derive(Default)]
pub struct Looks {
    known: Vec<Look>,
    outputs: Vec<(WpColorManagementOutputV1, Output)>,
    feedbacks: Vec<(WpColorManagementSurfaceFeedbackV1, Weak<WlSurface>)>,
    owed: Vec<(WpImageDescriptionInfoV1, Look)>,
    extra: u32,
    pub worn: bool,
}

const KNOWN: usize = 1024;

impl Looks {
    fn number(&mut self, look: &Look) -> u32 {
        if let Some(at) = self.known.iter().position(|known| known == look) {
            return at as u32 + 1;
        }
        if self.known.len() < KNOWN {
            self.known.push(*look);
            return self.known.len() as u32;
        }
        self.extra = self.extra.wrapping_add(1).max(1);
        KNOWN as u32 + self.extra
    }
}

pub fn global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<State, WpColorManagerV1, ()>(1, ())
}

fn wear(surface: &WlSurface, look: Option<Look>) {
    with_states(surface, |states| {
        states.cached_state.get::<Worn>().pending().look = look;
    });
}

fn hold(surface: &WlSurface, held: bool) -> bool {
    with_states(surface, |states| {
        states.data_map.insert_if_missing_threadsafe(Held::default);
        states.data_map.get::<Held>().unwrap().0.swap(held, Ordering::Relaxed)
    })
}

fn spot(x: i32, y: i32) -> grade::Point {
    [f64::from(x) / 1_000_000.0, f64::from(y) / 1_000_000.0]
}

fn spots(gamut: &Gamut) -> [i32; 8] {
    let all = [gamut.red, gamut.green, gamut.blue, gamut.white];
    let mut out = [0; 8];
    for (at, point) in all.iter().enumerate() {
        out[at * 2] = (point[0] * 1_000_000.0).round() as i32;
        out[at * 2 + 1] = (point[1] * 1_000_000.0).round() as i32;
    }
    out
}

fn ready(state: &mut State, description: &WpImageDescriptionV1, look: &Look) {
    description.ready(state.wayland.extras.looks.number(look));
}

fn tell(info: &WpImageDescriptionInfoV1, look: &Look) {
    let [r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y] = spots(&look.gamut);
    info.primaries(r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y);
    if let Some((name, _)) = GAMUTS.iter().find(|(_, gamut)| *gamut == look.gamut) {
        info.primaries_named(*name);
    }
    match look.transfer {
        Transfer::Power(power) if (power - 2.2).abs() > 1e-6 && (power - 2.4).abs() > 1e-6 && (power - 2.8).abs() > 1e-6 => {
            info.tf_power((power * 10_000.0).round() as u32);
        }
        Transfer::Srgb => info.tf_named(TransferFunction::Gamma22),
        curve => {
            if let Some((name, _)) = CURVES.iter().find(|(_, known)| match (known, &curve) {
                (Transfer::Power(a), Transfer::Power(b)) => (a - b).abs() < 1e-6,
                (a, b) => a == b,
            }) {
                info.tf_named(*name);
            }
        }
    }
    info.luminances((look.least * 10_000.0).round() as u32, look.most.round() as u32, look.white.round() as u32);
    let [r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y] = spots(&look.target.unwrap_or(look.gamut));
    info.target_primaries(r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y);
    let (least, most) = look.target_light.unwrap_or((look.least, look.most));
    info.target_luminance((least * 10_000.0).round() as u32, most.round() as u32);
    if let Some(cll) = look.max_cll {
        info.target_max_cll(cll.round() as u32);
    }
    if let Some(fall) = look.max_fall {
        info.target_max_fall(fall.round() as u32);
    }
    info.done();
}

impl State {
    pub fn tell_looks(&mut self) {
        for (info, look) in std::mem::take(&mut self.wayland.extras.looks.owed) {
            if info.is_alive() {
                tell(&info, &look);
            }
        }
    }

    pub fn looks_changed(&mut self) {
        let outputs = std::mem::take(&mut self.wayland.extras.looks.outputs);
        for (object, output) in &outputs {
            if !object.is_alive() {
                continue;
            }
            object.image_description_changed();
            if let Some(client) = object.client() {
                for wire in output.client_outputs(&client) {
                    if wire.version() >= 2 {
                        wire.done();
                    }
                }
            }
        }
        let feedbacks = std::mem::take(&mut self.wayland.extras.looks.feedbacks);
        for (object, surface) in &feedbacks {
            let Ok(surface) = surface.upgrade() else {
                continue;
            };
            if object.is_alive() {
                let look = self.preferred_look(&surface);
                object.preferred_changed(self.wayland.extras.looks.number(&look));
            }
        }
        let looks = &mut self.wayland.extras.looks;
        looks.outputs = outputs.into_iter().filter(|(object, _)| object.is_alive()).collect();
        looks.feedbacks = feedbacks.into_iter().filter(|(object, _)| object.is_alive()).collect();
    }
}

impl GlobalDispatch<WpColorManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        manager.supported_intent(RenderIntent::Perceptual);
        for feature in FEATURES {
            manager.supported_feature(feature);
        }
        for (name, _) in CURVES {
            manager.supported_tf_named(name);
        }
        for (name, _) in GAMUTS {
            manager.supported_primaries_named(name);
        }
        manager.done();
    }
}

impl Dispatch<WpColorManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &WpColorManagerV1,
        request: wp_color_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use wp_color_manager_v1::Request;
        match request {
            Request::GetOutput { id, output } => {
                let found = Output::from_resource(&output);
                let object = data_init.init(id, found.clone());
                if let Some(found) = found {
                    state.wayland.extras.looks.outputs.push((object, found));
                }
            }
            Request::GetSurface { id, surface } => {
                let object = data_init.init(id, surface.downgrade());
                if hold(&surface, true) {
                    object.post_error(
                        wp_color_manager_v1::Error::SurfaceExists,
                        "this surface already has a color management object",
                    );
                }
            }
            Request::GetSurfaceFeedback { id, surface } => {
                let object = data_init.init(id, surface.downgrade());
                state.wayland.extras.looks.feedbacks.push((object, surface.downgrade()));
            }
            Request::CreateIccCreator { obj } => {
                data_init.init(obj, ());
                manager.post_error(
                    wp_color_manager_v1::Error::UnsupportedFeature,
                    "color profiles from files are not supported",
                );
            }
            Request::CreateParametricCreator { obj } => {
                data_init.init(obj, Mutex::new(Params::default()));
            }
            Request::CreateWindowsScrgb { image_description } => {
                let mut look = Look::new(grade::SRGB, Transfer::Linear);
                (look.least, look.most, look.white) = (0.0, 80.0, 203.0);
                look.target = Some(grade::BT2020);
                look.target_light = Some((0.0, 10_000.0));
                let object = data_init.init(image_description, Described { look: Some(look), open: false });
                ready(state, &object, &look);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementOutputV1, Option<Output>> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _object: &WpColorManagementOutputV1,
        request: wp_color_management_output_v1::Request,
        output: &Option<Output>,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_color_management_output_v1::Request::GetImageDescription { image_description } = request {
            match output.as_ref().and_then(|output| state.screen_look(output)) {
                Some(look) => {
                    let object = data_init.init(image_description, Described { look: Some(look), open: true });
                    ready(state, &object, &look);
                }
                None => {
                    let object = data_init.init(image_description, Described { look: None, open: false });
                    object.failed(Cause::NoOutput, "the screen is gone".to_string());
                }
            }
        }
    }
}

impl Dispatch<WpColorManagementSurfaceV1, Weak<WlSurface>> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        object: &WpColorManagementSurfaceV1,
        request: wp_color_management_surface_v1::Request,
        surface: &Weak<WlSurface>,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use wp_color_management_surface_v1::{Error, Request};
        let surface = surface.upgrade();
        match request {
            Request::SetImageDescription { image_description, render_intent } => {
                let Ok(surface) = surface else {
                    object.post_error(Error::Inert, "the surface is gone");
                    return;
                };
                if !matches!(render_intent, WEnum::Value(RenderIntent::Perceptual)) {
                    object.post_error(Error::RenderIntent, "only the perceptual intent is supported");
                    return;
                }
                let Some(look) = image_description.data::<Described>().and_then(|described| described.look) else {
                    object.post_error(Error::ImageDescription, "the image description is not ready");
                    return;
                };
                state.wayland.extras.looks.worn = true;
                wear(&surface, Some(look));
            }
            Request::UnsetImageDescription => {
                let Ok(surface) = surface else {
                    object.post_error(Error::Inert, "the surface is gone");
                    return;
                };
                wear(&surface, None);
            }
            Request::Destroy => {
                if let Ok(surface) = surface {
                    wear(&surface, None);
                    hold(&surface, false);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, Weak<WlSurface>> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        object: &WpColorManagementSurfaceFeedbackV1,
        request: wp_color_management_surface_feedback_v1::Request,
        surface: &Weak<WlSurface>,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use wp_color_management_surface_feedback_v1::{Error, Request};
        let image_description = match request {
            Request::GetPreferred { image_description } => image_description,
            Request::GetPreferredParametric { image_description } => image_description,
            _ => return,
        };
        let Ok(surface) = surface.upgrade() else {
            data_init.init(image_description, Described { look: None, open: false });
            object.post_error(Error::Inert, "the surface is gone");
            return;
        };
        let look = state.preferred_look(&surface);
        let made = data_init.init(image_description, Described { look: Some(look), open: true });
        ready(state, &made, &look);
    }
}

impl Dispatch<WpImageDescriptionCreatorIccV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _object: &WpImageDescriptionCreatorIccV1,
        request: wp_image_description_creator_icc_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_image_description_creator_icc_v1::Request::Create { image_description } = request {
            let object = data_init.init(image_description, Described { look: None, open: false });
            object.failed(Cause::Unsupported, "color profiles from files are not supported".to_string());
        }
    }
}

impl Dispatch<WpImageDescriptionCreatorParamsV1, Mutex<Params>> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        object: &WpImageDescriptionCreatorParamsV1,
        request: wp_image_description_creator_params_v1::Request,
        params: &Mutex<Params>,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use wp_image_description_creator_params_v1::{Error, Request};
        let mut params = params.lock().unwrap();
        let again = |object: &WpImageDescriptionCreatorParamsV1| {
            object.post_error(Error::AlreadySet, "this property is already set");
        };
        match request {
            Request::SetTfNamed { tf } => {
                if params.curve.is_some() {
                    return again(object);
                }
                let found = CURVES.iter().find(|(name, _)| WEnum::Value(*name) == tf);
                match found {
                    Some((_, curve)) => params.curve = Some(*curve),
                    None => object.post_error(Error::InvalidTf, "this transfer function is not supported"),
                }
            }
            Request::SetTfPower { eexp } => {
                if params.curve.is_some() {
                    return again(object);
                }
                match (10_000..=100_000).contains(&eexp) {
                    true => params.curve = Some(Transfer::Power(f64::from(eexp) / 10_000.0)),
                    false => object.post_error(Error::InvalidTf, "the exponent must be from 1.0 to 10.0"),
                }
            }
            Request::SetPrimariesNamed { primaries } => {
                if params.gamut.is_some() {
                    return again(object);
                }
                let found = GAMUTS.iter().find(|(name, _)| WEnum::Value(*name) == primaries);
                match found {
                    Some((_, gamut)) => params.gamut = Some(*gamut),
                    None => object.post_error(Error::InvalidPrimariesNamed, "these primaries are not supported"),
                }
            }
            Request::SetPrimaries { r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y } => {
                if params.gamut.is_some() {
                    return again(object);
                }
                params.gamut = Some(Gamut {
                    red: spot(r_x, r_y),
                    green: spot(g_x, g_y),
                    blue: spot(b_x, b_y),
                    white: spot(w_x, w_y),
                });
            }
            Request::SetLuminances { min_lum, max_lum, reference_lum } => {
                if params.lights.is_some() {
                    return again(object);
                }
                let least = f64::from(min_lum) / 10_000.0;
                let (most, white) = (f64::from(max_lum), f64::from(reference_lum));
                params.lights = Some((least, most, white));
            }
            Request::SetMasteringDisplayPrimaries { r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y } => {
                if params.target.is_some() {
                    return again(object);
                }
                params.target = Some(Gamut {
                    red: spot(r_x, r_y),
                    green: spot(g_x, g_y),
                    blue: spot(b_x, b_y),
                    white: spot(w_x, w_y),
                });
            }
            Request::SetMasteringLuminance { min_lum, max_lum } => {
                if params.target_light.is_some() {
                    return again(object);
                }
                let (least, most) = (f64::from(min_lum) / 10_000.0, f64::from(max_lum));
                if most <= least {
                    object.post_error(Error::InvalidLuminance, "the mastering maximum must be above the minimum");
                    return;
                }
                params.target_light = Some((least, most));
            }
            Request::SetMaxCll { max_cll } => {
                if params.max_cll.is_some() {
                    return again(object);
                }
                params.max_cll = Some(f64::from(max_cll));
            }
            Request::SetMaxFall { max_fall } => {
                if params.max_fall.is_some() {
                    return again(object);
                }
                params.max_fall = Some(f64::from(max_fall));
            }
            Request::Create { image_description } => {
                let (Some(curve), Some(gamut)) = (params.curve, params.gamut) else {
                    data_init.init(image_description, Described { look: None, open: false });
                    object.post_error(Error::IncompleteSet, "the transfer function and the primaries must be set");
                    return;
                };
                let mut look = Look::new(gamut, curve);
                if let Some((least, most, white)) = params.lights {
                    let most = match curve {
                        Transfer::Pq => least + 10_000.0,
                        _ => most,
                    };
                    if most <= least || white <= least {
                        data_init.init(image_description, Described { look: None, open: false });
                        object.post_error(Error::InvalidLuminance, "the luminances are out of order");
                        return;
                    }
                    (look.least, look.most, look.white) = (least, most, white);
                }
                if let (Some(cll), Some(fall)) = (params.max_cll, params.max_fall)
                    && fall > cll
                {
                    data_init.init(image_description, Described { look: None, open: false });
                    object.post_error(Error::InvalidLuminance, "the frame average is above the content maximum");
                    return;
                }
                look.target = params.target;
                look.target_light = params.target_light;
                look.max_cll = params.max_cll.filter(|nits| *nits > 0.0);
                look.max_fall = params.max_fall.filter(|nits| *nits > 0.0);
                let sound = gamut.usable() && look.target.is_none_or(|target| target.usable());
                match sound {
                    true => {
                        let made = data_init.init(image_description, Described { look: Some(look), open: false });
                        ready(state, &made, &look);
                    }
                    false => {
                        let made = data_init.init(image_description, Described { look: None, open: false });
                        made.failed(Cause::Unsupported, "these primaries do not make a color space".to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionV1, Described> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        object: &WpImageDescriptionV1,
        request: wp_image_description_v1::Request,
        described: &Described,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_image_description_v1::Request::GetInformation { information } = request {
            let info = data_init.init(information, ());
            let Some(look) = described.look.as_ref() else {
                object.post_error(wp_image_description_v1::Error::NotReady, "the image description is not ready");
                return;
            };
            if !described.open {
                object.post_error(
                    wp_image_description_v1::Error::NoInformation,
                    "this image description gives no information",
                );
                return;
            }
            state.wayland.extras.looks.owed.push((info, *look));
            state.looks_owed();
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _object: &WpImageDescriptionInfoV1,
        _request: wp_image_description_info_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}
