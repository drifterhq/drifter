use crate::color::{invert, times};

pub type Point = [f64; 2];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gamut {
    pub red: Point,
    pub green: Point,
    pub blue: Point,
    pub white: Point,
}

const D65: Point = [0.3127, 0.3290];
const C: Point = [0.310, 0.316];

pub const SRGB: Gamut = Gamut { red: [0.64, 0.33], green: [0.30, 0.60], blue: [0.15, 0.06], white: D65 };
pub const PAL_M: Gamut = Gamut { red: [0.67, 0.33], green: [0.21, 0.71], blue: [0.14, 0.08], white: C };
pub const PAL: Gamut = Gamut { red: [0.64, 0.33], green: [0.29, 0.60], blue: [0.15, 0.06], white: D65 };
pub const NTSC: Gamut = Gamut { red: [0.630, 0.340], green: [0.310, 0.595], blue: [0.155, 0.070], white: D65 };
pub const FILM: Gamut = Gamut { red: [0.681, 0.319], green: [0.243, 0.692], blue: [0.145, 0.049], white: C };
pub const BT2020: Gamut = Gamut { red: [0.708, 0.292], green: [0.170, 0.797], blue: [0.131, 0.046], white: D65 };
pub const XYZ: Gamut = Gamut { red: [1.0, 0.0], green: [0.0, 1.0], blue: [0.0, 0.0], white: [1.0 / 3.0, 1.0 / 3.0] };
pub const DCI_P3: Gamut = Gamut { red: [0.680, 0.320], green: [0.265, 0.690], blue: [0.150, 0.060], white: [0.314, 0.351] };
pub const DISPLAY_P3: Gamut = Gamut { red: [0.680, 0.320], green: [0.265, 0.690], blue: [0.150, 0.060], white: D65 };
pub const ADOBE_RGB: Gamut = Gamut { red: [0.64, 0.33], green: [0.21, 0.71], blue: [0.15, 0.06], white: D65 };

fn solid(point: Point) -> [f64; 3] {
    let y = point[1].max(1e-9);
    [point[0] / y, 1.0, (1.0 - point[0] - point[1]) / y]
}

fn apply(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

impl Gamut {
    pub fn usable(&self) -> bool {
        let all = [self.red, self.green, self.blue, self.white];
        all.iter().flatten().all(|v| v.is_finite()) && self.white[1] > 1e-6 && self.to_xyz().is_some()
    }

    pub fn to_xyz(&self) -> Option<[[f64; 3]; 3]> {
        let (r, g, b) = (solid(self.red), solid(self.green), solid(self.blue));
        let columns = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
        let scale = apply(invert(columns)?, solid(self.white));
        let mut out = columns;
        for row in &mut out {
            for (cell, by) in row.iter_mut().zip(scale) {
                *cell *= by;
            }
        }
        Some(out)
    }

    pub fn toward(&self, other: &Gamut) -> Option<[[f64; 3]; 3]> {
        let from = self.to_xyz()?;
        let to = invert(other.to_xyz()?)?;
        Some(times(to, times(adapt(self.white, other.white)?, from)))
    }
}

const BRADFORD: [[f64; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

fn adapt(from: Point, to: Point) -> Option<[[f64; 3]; 3]> {
    if (from[0] - to[0]).abs() < 1e-6 && (from[1] - to[1]).abs() < 1e-6 {
        return Some([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    }
    let (a, b) = (apply(BRADFORD, solid(from)), apply(BRADFORD, solid(to)));
    let scale = [
        [b[0] / a[0], 0.0, 0.0],
        [0.0, b[1] / a[1], 0.0],
        [0.0, 0.0, b[2] / a[2]],
    ];
    Some(times(invert(BRADFORD)?, times(scale, BRADFORD)))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Transfer {
    Pq,
    Hlg,
    Srgb,
    Linear,
    Power(f64),
}

impl Transfer {
    pub fn lights(&self) -> (f64, f64, f64) {
        match self {
            Transfer::Pq => (0.005, 10_000.0, 203.0),
            Transfer::Hlg => (0.005, 1000.0, 203.0),
            Transfer::Power(power) if (*power - 2.4).abs() < 1e-6 => (0.01, 100.0, 100.0),
            _ => (0.2, 80.0, 80.0),
        }
    }

    fn kind(&self) -> (f32, f32) {
        match self {
            Transfer::Pq => (0.0, 1.0),
            Transfer::Hlg => (1.0, 1.0),
            Transfer::Srgb => (2.0, 1.0),
            Transfer::Linear => (3.0, 1.0),
            Transfer::Power(power) => (4.0, *power as f32),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub gamut: Gamut,
    pub transfer: Transfer,
    pub least: f64,
    pub most: f64,
    pub white: f64,
    pub target: Option<Gamut>,
    pub target_light: Option<(f64, f64)>,
    pub max_cll: Option<f64>,
    pub max_fall: Option<f64>,
}

impl Look {
    pub fn new(gamut: Gamut, transfer: Transfer) -> Look {
        let (least, most, white) = transfer.lights();
        Look { gamut, transfer, least, most, white, target: None, target_light: None, max_cll: None, max_fall: None }
    }

    pub fn plain() -> Look {
        Look::new(SRGB, Transfer::Srgb)
    }

    pub fn is_plain(&self) -> bool {
        let tame = matches!(self.transfer, Transfer::Srgb)
            || matches!(self.transfer, Transfer::Power(power) if (power - 2.2).abs() < 0.011);
        tame && self.gamut == SRGB && (self.most - self.white).abs() < 1e-6
    }

    pub fn brightest(&self) -> f64 {
        let stated = [self.max_cll, self.target_light.map(|(_, most)| most)]
            .into_iter()
            .flatten()
            .filter(|nits| *nits > 0.0)
            .fold(f64::INFINITY, f64::min);
        let cap = match self.transfer {
            Transfer::Linear => 10_000.0,
            _ => self.most,
        };
        let most = if stated.is_finite() { stated.min(cap) } else { cap };
        most / self.white.max(1e-6)
    }

    pub fn tone(&self, room: f64) -> Option<Tone> {
        if self.is_plain() {
            return None;
        }
        let matrix = self.gamut.toward(&SRGB)?;
        let (kind, power) = self.transfer.kind();
        let gain = self.most / self.white.max(1e-6);
        let room = room.max(1.0);
        let top = self.brightest();
        let shoulder = match top > room + 1e-6 {
            true => [(room * KNEE) as f32, room as f32, top as f32],
            false => [0.0, 0.0, 0.0],
        };
        let mut gamut = [0f32; 9];
        for (row, line) in matrix.iter().enumerate() {
            for (col, cell) in line.iter().enumerate() {
                gamut[col * 3 + row] = *cell as f32;
            }
        }
        Some(Tone { kind, power, gamut, gain: gain as f32, shoulder })
    }
}

pub const KNEE: f64 = 0.6;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tone {
    pub kind: f32,
    pub power: f32,
    pub gamut: [f32; 9],
    pub gain: f32,
    pub shoulder: [f32; 3],
}

pub fn screen_look(hdr: Option<(f64, f64)>) -> Look {
    match hdr {
        Some((white, most)) => Look {
            gamut: BT2020,
            transfer: Transfer::Pq,
            least: 0.005,
            most: 10_000.0,
            white,
            target: Some(BT2020),
            target_light: Some((0.005, most.max(white))),
            max_cll: None,
            max_fall: None,
        },
        None => Look::plain(),
    }
}

pub fn to_bt2020(white: [f64; 3]) -> [f32; 9] {
    let warm = [[white[0], 0.0, 0.0], [0.0, white[1], 0.0], [0.0, 0.0, white[2]]];
    let matrix = times(crate::hdr::BT709_TO_BT2020, warm);
    let mut out = [0f32; 9];
    for (row, line) in matrix.iter().enumerate() {
        for (col, cell) in line.iter().enumerate() {
            out[col * 3 + row] = *cell as f32;
        }
    }
    out
}

const HEAD: &str = "#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;
vec3 srgb_decode(vec3 e) {
  vec3 a = abs(e);
  vec3 low = a / 12.92;
  vec3 high = pow((a + 0.055) / 1.055, vec3(2.4));
  return sign(e) * mix(low, high, step(0.04045, a));
}
vec3 srgb_encode(vec3 l) {
  vec3 a = abs(l);
  vec3 low = a * 12.92;
  vec3 high = 1.055 * pow(a, vec3(1.0 / 2.4)) - 0.055;
  return sign(l) * mix(low, high, step(0.0031308, a));
}
float grain() {
  return fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5;
}
";

const TONE_BODY: &str = "uniform float kind;
uniform float power;
uniform mat3 gamut;
uniform float gain;
uniform vec3 shoulder;
vec3 pq_decode(vec3 e) {
  vec3 p = pow(max(e, 0.0), vec3(1.0 / 78.84375));
  return pow(max(p - 0.8359375, 0.0) / (18.8515625 - 18.6875 * p), vec3(1.0 / 0.1593017578125));
}
vec3 hlg_decode(vec3 e) {
  vec3 v = clamp(e, 0.0, 1.0);
  vec3 low = v * v / 3.0;
  vec3 high = (exp((v - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
  vec3 scene = mix(low, high, step(0.5, v));
  float y = dot(scene, vec3(0.2627, 0.6780, 0.0593));
  return scene * pow(max(y, 1e-6), 0.2);
}
void main() {
  vec4 c = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
  c.a = 1.0;
#endif
  vec3 e = c.a > 0.0 ? c.rgb / c.a : vec3(0.0);
  vec3 l;
  if (kind < 0.5) l = pq_decode(e);
  else if (kind < 1.5) l = hlg_decode(e);
  else if (kind < 2.5) l = srgb_decode(e);
  else if (kind < 3.5) l = e;
  else l = sign(e) * pow(abs(e), vec3(power));
  l = gamut * l * gain;
  float y = dot(l, vec3(0.2126, 0.7152, 0.0722));
  if (shoulder.z > shoulder.y && y > shoulder.x) {
    float t = clamp((y - shoulder.x) / (shoulder.z - shoulder.x), 0.0, 1.0);
    float p = (shoulder.z - shoulder.x) / (shoulder.y - shoulder.x);
    float to = shoulder.x + (shoulder.y - shoulder.x) * (1.0 - pow(1.0 - t, p));
    l *= to / y;
  }
  gl_FragColor = vec4(srgb_encode(l) * c.a, c.a) * alpha;
}
";

const PQ_BODY: &str = "uniform mat3 gamut;
uniform float white;
uniform float most;
uniform float steps;
void main() {
  vec3 l = gamut * srgb_decode(texture2D(tex, v_coords).rgb);
  l = clamp(l * white, 0.0, most);
  vec3 p = pow(l, vec3(0.1593017578125));
  vec3 e = pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), vec3(78.84375));
  gl_FragColor = vec4(e + grain() / steps, 1.0) * alpha;
}
";

const CUBE_BODY: &str = "uniform sampler2D cube;
uniform float cells;
uniform float steps;
void main() {
  vec3 e = clamp(texture2D(tex, v_coords).rgb, 0.0, 1.0);
  float z = e.b * (cells - 1.0);
  float low = floor(z);
  float high = min(low + 1.0, cells - 1.0);
  vec2 at = (e.rg * (cells - 1.0) + 0.5) / cells;
  vec3 a = texture2D(cube, vec2((low + at.x) / cells, at.y)).rgb;
  vec3 b = texture2D(cube, vec2((high + at.x) / cells, at.y)).rgb;
  gl_FragColor = vec4(mix(a, b, z - low) + grain() / steps, 1.0) * alpha;
}
";

pub fn tone_source() -> String {
    format!("{HEAD}{TONE_BODY}")
}

pub fn pq_source() -> String {
    format!("{HEAD}{PQ_BODY}")
}

pub fn cube_source() -> String {
    format!("{HEAD}{CUBE_BODY}")
}
