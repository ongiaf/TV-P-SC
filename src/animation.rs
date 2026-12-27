//! A track stores a drawing once, independently of how often it is exposed.
use crate::Raster;
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use std::io::{Read, Write};

#[derive(Clone, Default)]
pub(crate) struct LayerMeta {
    pub locked: bool,
    pub pre: u16,
    pub post: u16,
    pub group: Vec<String>,
    pub color: Option<[u8; 3]>,
    pub clipping: bool,
}

#[derive(Clone, Default)]
pub(crate) struct CameraKey {
    pub frame: f64,
    pub x: f64,
    pub y: f64,
    pub rotation: f64,
    pub zoom: f64,
}

#[derive(Clone, Default)]
pub(crate) struct ProjectMeta {
    pub name: String,
    pub dpi: f64,
    pub markers: Vec<(u32, String)>,
    pub onion: Option<(u32, u32)>,
    pub icc: Vec<u8>,
    pub camera: Vec<CameraKey>,
    pub audio: Vec<std::collections::BTreeMap<String, String>>,
}

// TVPaint's IMRK records carry a zero-based layer index and a color.
pub(crate) fn image_mark(name: &str) -> Option<(usize, u32)> {
    let (layer, color) = name.strip_prefix("TVPP IMRK ")?.split_once(' ')?;
    Some((layer.parse().ok()?, color.parse().ok()?))
}

pub(crate) struct Document {
    pub meta: ProjectMeta,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub frames: u32,
    pub current: u32,
    pub layers: Vec<Layer>, // top first
}

pub(crate) struct Layer {
    pub meta: LayerMeta,
    pub name: String,
    pub visible: bool,
    pub opacity: u8,
    pub blend: u32,
    pub start: u32,
    pub exposures: Vec<Exposure>,
    pub cels: Vec<Cel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exposure {
    Blank,
    Hold,
    Cel(usize),
}

/// Cropped straight RGBA. The sample has over a thousand distinct drawings;
/// retaining one full canvas per drawing would need tens of gigabytes.
#[derive(Clone)]
pub(crate) struct Cel {
    pub name: String,
    pub x: i64,
    pub y: i64,
    pub width: u32,
    pub height: u32,
    data: Vec<u8>,
}

impl Cel {
    pub fn new(image: Raster, x: i64, y: i64) -> Result<Self, String> {
        let (w, h) = (image.width as usize, image.height as usize);
        if w == 0 || h == 0 || w * h > 32_000_000 || image.rgba.len() != w * h * 4 {
            return Err("Invalid cel size".into());
        }
        let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
        for (line, row) in image.rgba.chunks_exact(w * 4).enumerate() {
            if let Some(a) = row.chunks_exact(4).position(|p| p[3] != 0) {
                left = left.min(a);
                right = right.max(row.chunks_exact(4).rposition(|p| p[3] != 0).unwrap() + 1);
                top = top.min(line);
                bottom = line + 1;
            }
        }
        if bottom == 0 {
            return Ok(Self {
                name: String::new(),
                x: 0,
                y: 0,
                width: 0,
                height: 0,
                data: Vec::new(),
            });
        }
        let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
        for row in image.rgba[top * w * 4..bottom * w * 4].chunks_exact(w * 4) {
            z.write_all(&row[left * 4..right * 4])
                .map_err(|e| e.to_string())?;
        }
        Ok(Self {
            name: String::new(),
            x: x.checked_add(left as i64).ok_or("Invalid cel x")?,
            y: y.checked_add(top as i64).ok_or("Invalid cel y")?,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
            data: z.finish().map_err(|e| e.to_string())?,
        })
    }

    pub fn pixels(&self) -> Result<Vec<u8>, String> {
        let mut rgba = vec![0; self.width as usize * self.height as usize * 4];
        ZlibDecoder::new(&self.data[..])
            .read_exact(&mut rgba)
            .map_err(|e| e.to_string())?;
        Ok(rgba)
    }

    pub fn raster(&self, width: u32, height: u32) -> Result<Raster, String> {
        let mut full = csp_format::RgbaImage::try_new(width, height).map_err(|e| e.to_string())?;
        if self.width != 0 {
            let image = csp_format::RgbaImage {
                width: self.width,
                height: self.height,
                pixels: self.pixels()?,
            };
            full.paste(&image, self.x, self.y);
        }
        Ok(Raster {
            width,
            height,
            rgba: full.pixels,
        })
    }
}

impl Layer {
    // Resolve each hold once. TVPaint anchors both pre and post cycles at
    // the first frame, and ping-pong does not repeat either endpoint.
    pub fn timeline(&self, frames: u32) -> Result<Vec<Exposure>, String> {
        let n = self.exposures.len() as i64;
        if n == 0 {
            return Err(format!("{}: empty track", self.name));
        }
        let mut last = Exposure::Blank;
        let drawings: Vec<_> = self
            .exposures
            .iter()
            .map(|&e| {
                if e != Exposure::Hold {
                    last = e;
                }
                last
            })
            .collect();
        let mut result = Vec::with_capacity(frames as usize);
        let mut preceding = None;
        for f in 0..frames {
            let rel = i64::from(f) - i64::from(self.start);
            let current = if (0..n).contains(&rel) {
                drawings[rel as usize]
            } else {
                let mode = if rel < 0 {
                    self.meta.pre
                } else {
                    self.meta.post
                };
                match mode {
                    0 => Exposure::Blank,
                    1 => drawings[rel.rem_euclid(n) as usize],
                    2 if n > 1 => {
                        let period = 2 * n - 2;
                        let i = rel.rem_euclid(period);
                        drawings[i.min(period - i) as usize]
                    }
                    2 | 3 => drawings[rel.clamp(0, n - 1) as usize],
                    _ => return Err(format!("{}: unsupported layer behavior {mode}", self.name)),
                }
            };
            let explicit = (0..n).contains(&rel) && self.exposures[rel as usize] != Exposure::Hold;
            result.push(if preceding == Some(current) && !explicit {
                Exposure::Hold
            } else {
                current
            });
            preceding = Some(current);
        }
        Ok(result)
    }
}

impl Document {
    /// Compare each exposed raster, including hidden layers. Holds need no
    /// second decode; references must preserve identity as well as colour.
    pub fn verify(&self, decoded: &Self) -> Result<(), String> {
        if (self.width, self.height, self.frames, self.layers.len())
            != (
                decoded.width,
                decoded.height,
                decoded.frames,
                decoded.layers.len(),
            )
            || (self.frames > 1 && (self.fps - decoded.fps).abs() > 0.001)
        {
            return Err(format!(
                "图层或时间轴不匹配：{} 层 {} 帧 → {} 层 {} 帧",
                self.layers.len(),
                self.frames,
                decoded.layers.len(),
                decoded.frames
            ));
        }
        for (a, b) in self.layers.iter().zip(&decoded.layers) {
            if a.name != b.name
                || a.visible != b.visible
                || a.opacity != b.opacity
                || a.meta.locked != b.meta.locked
            {
                return Err(format!("图层属性变化：{} → {}", a.name, b.name));
            }
            let mut matched = std::collections::HashMap::new();
            let mut used = std::collections::HashSet::new();
            for (frame, (before, after)) in a
                .timeline(self.frames)?
                .into_iter()
                .zip(b.timeline(self.frames)?)
                .enumerate()
            {
                let issue = |reason: &str| format!("{}，第 {} 帧：{reason}", a.name, frame + 1);
                match (before, after) {
                    (Exposure::Cel(i), Exposure::Cel(j)) => {
                        if let Some(previous) = matched.insert(i, j) {
                            if previous != j {
                                return Err(issue("动画纸引用变化"));
                            }
                            continue;
                        }
                        if !used.insert(j) {
                            return Err(issue("不同动画纸被合并"));
                        }
                        let (p, q) = (&a.cels[i], &b.cels[j]);
                        if (p.x, p.y, p.width, p.height) != (q.x, q.y, q.width, q.height) {
                            return Err(issue("图像位置或尺寸变化"));
                        }
                        if p.data != q.data {
                            let (x, y) = (p.pixels()?, q.pixels()?);
                            for (index, (u, v)) in
                                x.chunks_exact(4).zip(y.chunks_exact(4)).enumerate()
                            {
                                // TVPaint uses 8-bit premultiplied alpha. Compare in that space.
                                let pm = |c: u8, a: u8| (u16::from(c) * u16::from(a) + 127) / 255;
                                if u[3] != v[3] || (0..3).any(|c| pm(u[c], u[3]) != pm(v[c], v[3]))
                                {
                                    return Err(issue(&format!(
                                        "像素不一致 ({}, {})",
                                        p.x + index as i64 % i64::from(p.width),
                                        p.y + index as i64 / i64::from(p.width)
                                    )));
                                }
                            }
                        }
                    }
                    (Exposure::Blank, Exposure::Cel(j)) if b.cels[j].width == 0 => (),
                    _ if before == after => (),
                    _ => return Err(issue("曝光不一致")),
                }
            }
        }
        Ok(())
    }
}
