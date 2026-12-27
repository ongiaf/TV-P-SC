//! TVPaint 11 clip, including layer-local exposures. The container is big-endian.
//! Layout: https://github.com/flablog/opentvp/blob/main/docs/FORMAT.md
use crate::{Cel, Document, Exposure, Layer, Raster};
use flate2::read::ZlibDecoder;
use std::io::Read;

type Result<T, E = String> = std::result::Result<T, E>;

fn take<'a>(data: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (part, rest) = data.split_at_checked(len).ok_or("Truncated TVPP data")?;
    *data = rest;
    Ok(part)
}

fn word(data: &mut &[u8]) -> Result<usize> {
    Ok(u32::from_be_bytes(take(data, 4)?.try_into().unwrap()) as usize)
}

fn section(data: &[u8], id: u32) -> Result<&[u8]> {
    match sections(data, id)?.as_slice() {
        [part] => Ok(*part),
        [] => Err(format!("Missing TVPP section {id:08x}")),
        _ => Err(format!("Duplicate TVPP section {id:08x}")),
    }
}

fn sections(mut data: &[u8], id: u32) -> Result<Vec<&[u8]>> {
    let mut found = Vec::new();
    while !data.is_empty() {
        let guid = take(&mut data, 16)?;
        let len = u64::from_be_bytes(take(&mut data, 8)?.try_into().unwrap());
        let payload = take(
            &mut data,
            usize::try_from(len).map_err(|_| "Invalid TVPP section")?,
        )?;
        if guid.starts_with(&id.to_be_bytes()) {
            if found.len() >= 10000 {
                return Err("Too many TVPP sections".into());
            }
            found.push(payload);
        }
    }
    Ok(found)
}

fn clip_list(root: &[u8]) -> Result<Vec<&[u8]>> {
    let mut parts = Vec::new();
    for scene in sections(root, 0x338631b2)? {
        parts.extend(sections(scene, 0x3389b846)?);
        if parts.len() > 10_000 {
            return Err("Too many TVPaint clips".into());
        }
    }
    Ok(parts)
}

fn clip_header(clip: &[u8]) -> Result<std::collections::BTreeMap<String, String>> {
    kv_pairs(section(clip, 0x3387e34a)?)
}

pub(crate) fn clips(input: &[u8]) -> Result<Vec<String>> {
    let root = section(input, 0x3384780e)?;
    clip_list(root)?
        .into_iter()
        .enumerate()
        .map(|(i, clip)| {
            Ok(clip_header(clip)?
                .remove("Name")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Clip {}", i + 1)))
        })
        .collect()
}

fn kv_pairs(mut data: &[u8]) -> Result<std::collections::BTreeMap<String, String>> {
    let count = word(&mut data)?;
    if count > 100_000 {
        return Err("TVPP metadata too large".into());
    }
    let mut out = std::collections::BTreeMap::new();
    for _ in 0..count {
        let key = utf16be(&mut data)?;
        let value = utf16be(&mut data)?;
        out.insert(key, value);
    }
    Ok(out)
}

fn utf16be(data: &mut &[u8]) -> Result<String> {
    let n = u16::from_be_bytes(take(data, 2)?.try_into().unwrap()) as usize;
    let bytes = take(data, n.checked_mul(2).ok_or("TVPP metadata overflow")?)?;
    let units = bytes
        .chunks_exact(2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]));
    Ok(String::from_utf16_lossy(&units.collect::<Vec<_>>()))
}

fn decompress(mut data: &[u8]) -> Result<Vec<u8>> {
    let header = take(&mut data, 8)?;
    let size = word(&mut &header[4..])? + 8;
    let compressed_size = data.len();
    if size > 160 * 1024 * 1024
        || take(&mut data, 4)? != b"czmp"
        || word(&mut data)? > compressed_size
    {
        return Err("Invalid TVPP ZCHK".into());
    }
    let count = word(&mut data)?;
    let mut out = Vec::with_capacity(size);
    for _ in 0..count {
        let method = word(&mut data)?;
        let raw = word(&mut data)?;
        let stored = word(&mut data)?;
        let end = out.len() + raw;
        if method != 100 || raw > 65536 || end > size {
            return Err("Unsupported TVPP compression block".into());
        }
        ZlibDecoder::new(take(&mut data, stored)?)
            .take(raw as u64 + 1)
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
        if out.len() != end {
            return Err("Wrong TVPP block size".into());
        }
    }
    if out.len() != size || !out.starts_with(header) || data.len() > 1 {
        return Err("Inconsistent TVPP image header".into());
    }
    Ok(out)
}

// Each PackBits record counts 4-byte pixels, and ends inside the current scanline.
fn unpack(mut input: &[u8], rows: &mut [u8], stride: usize, width: usize) -> Result<()> {
    for row in rows.chunks_mut(stride) {
        let mut dst = &mut row[..width * 4];
        while !dst.is_empty() {
            let c = take(&mut input, 1)?[0] as usize;
            let n = if c < 128 { c + 1 } else { 257 - c };
            let (run, rest) = dst
                .split_at_mut_checked(n * 4)
                .ok_or("Invalid TVPP pixel run")?;
            if c < 128 {
                run.copy_from_slice(take(&mut input, n * 4)?);
            } else {
                let pixel = take(&mut input, 4)?;
                for p in run.chunks_exact_mut(4) {
                    p.copy_from_slice(pixel);
                }
            }
            dst = rest;
        }
    }
    if input.len() > 1 {
        return Err("Trailing TVPP pixels".into());
    }
    Ok(())
}

// Tile references address the current image (0) or the previous drawing (1).
fn tiled(mut data: &[u8], pixels: &mut [u8], previous: &[u8], w: usize, h: usize) -> Result<()> {
    let thumb = word(&mut data)?;
    take(&mut data, thumb)?;
    let columns = w.div_ceil(64);
    let count = word(&mut data)?;
    if count != columns * h.div_ceil(64) {
        return Err("Invalid TVPP tile count".into());
    }
    let offset = |i: usize| (i / columns * w + i % columns) * 64 * 4;
    for i in 0..count {
        let size = word(&mut data)?;
        let start = offset(i);
        let width = 64.min(w - i % columns * 64);
        let height = 64.min(h - i / columns * 64);
        if size > 0 {
            let end = start + ((height - 1) * w + width) * 4;
            unpack(
                take(&mut data, size)?,
                &mut pixels[start..end],
                w * 4,
                width,
            )?;
        } else {
            let source = word(&mut data)?;
            let index = word(&mut data)?;
            if source > 1
                || index >= count
                || (source == 0 && index >= i)
                || index % columns * 64 + width > w
                || index / columns * 64 + height > h
            {
                return Err("Invalid TVPP tile reference".into());
            }
            for y in 0..height {
                let from = offset(index) + y * w * 4;
                let to = start + y * w * 4;
                if source == 0 {
                    pixels.copy_within(from..from + width * 4, to);
                } else {
                    pixels[to..to + width * 4].copy_from_slice(&previous[from..from + width * 4]);
                }
            }
        }
    }
    Ok(())
}

fn channel_order(mut data: &[u8]) -> Result<[usize; 4]> {
    if word(&mut data)? != 4 {
        return Err("Expected four TVPP channels".into());
    }
    let mut order = [4; 4];
    for index in 0..4 {
        let id = match word(&mut data)? {
            0x10008 => 0,
            0x20008 => 1,
            0x30008 => 2,
            0x110008 => 3,
            _ => return Err("Unsupported TVPP channel layout".into()),
        };
        order[id] = index;
    }
    if order.contains(&4) {
        return Err("Missing TVPP channel".into());
    }
    Ok(order)
}

fn drawing(
    layer: &mut Layer,
    data: &[u8],
    dbod: bool,
    size: (usize, usize),
    order: [usize; 4],
    previous: &mut Vec<u8>,
) -> Result<()> {
    let (w, h) = size;
    let mut payload = data;
    if !dbod {
        match word(&mut payload)? {
            6 => {
                layer.exposures.push(Exposure::Hold);
                return Ok(());
            }
            5 => {
                previous.fill(0);
                layer.exposures.push(Exposure::Blank);
                return Ok(());
            }
            2 => {
                let frame = word(&mut payload)?;
                let exp = layer
                    .exposures
                    .get(..=frame)
                    .ok_or("Invalid TVPP drawing reference")?
                    .iter()
                    .rev()
                    .find(|&&x| x != Exposure::Hold)
                    .copied()
                    .unwrap_or(Exposure::Blank);
                previous.fill(0);
                if let Exposure::Cel(index) = exp {
                    let r = layer.cels[index].raster(w as u32, h as u32)?;
                    for (dst, src) in previous.chunks_exact_mut(4).zip(r.rgba.chunks_exact(4)) {
                        dst[order[3]] = src[3];
                        for c in 0..3 {
                            dst[order[c]] =
                                ((u16::from(src[c]) * u16::from(src[3]) + 127) / 255) as u8;
                        }
                    }
                }
                layer.exposures.push(exp);
                return Ok(());
            }
            64 => (),
            other => return Err(format!("Unknown TVPP SRAW {other}")),
        }
    }
    let mut raw = vec![0; w * h * 4];
    if dbod {
        unpack(payload, &mut raw, w * 4, w)?;
    } else {
        tiled(payload, &mut raw, previous, w, h)?;
    }
    std::mem::swap(&mut raw, previous);
    for (p, s) in raw.chunks_exact_mut(4).zip(previous.chunks_exact(4)) {
        let a = u32::from(s[order[3]]);
        if a == 0 {
            p.fill(0);
            continue;
        }
        p[3] = a as u8;
        for c in 0..3 {
            p[c] = ((u32::from(s[order[c]]) * 255 + a / 2) / a).min(255) as u8;
        }
    }
    let cel = Cel::new(
        Raster {
            width: w as u32,
            height: h as u32,
            rgba: raw,
        },
        0,
        0,
    )?;
    layer.exposures.push(Exposure::Cel(layer.cels.len()));
    layer.cels.push(cel);
    Ok(())
}

// TVPaint stores UTF-8 INI fragments alongside binary chunks. Parse only
// referenced fields, never load external files or execute project content.
fn ini(bytes: &[u8]) -> impl Iterator<Item = (&str, &str, &str)> {
    let mut section = "";
    std::str::from_utf8(bytes)
        .unwrap_or_default()
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(move |line| {
            let line = line.trim_end_matches('\0');
            if let Some(title) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                section = title;
                return None;
            }
            let (key, value) = line.split_once('=')?;
            Some((section, key, value))
        })
}

fn read_names(layer: &mut Layer, data: &[u8]) {
    for (section, frame, name) in ini(data) {
        if !matches!(section, "images name" | "result images name") || name.is_empty() {
            continue;
        }
        let Ok(frame) = frame.parse::<usize>() else {
            continue;
        };
        if let Some(&Exposure::Cel(i)) = layer.exposures.get(frame) {
            if layer.cels[i].name.is_empty() {
                layer.cels[i].name = name.to_owned();
            }
        }
    }
}

fn read_palette(bytes: &[u8], palette: &mut [crate::LayerMeta]) {
    for (section, key, value) in ini(bytes) {
        if !matches!(section, "guigroup" | "guiobjectcolors") {
            continue;
        }
        if let Some(index) = key
            .strip_prefix("name")
            .and_then(|s| s.parse::<usize>().ok())
        {
            if let Some(entry) = palette.get_mut(index) {
                entry.group = if value.is_empty() {
                    Vec::new()
                } else {
                    vec![value.to_owned()]
                };
            }
        } else if let Some(index) = key
            .strip_prefix("color")
            .and_then(|s| s.parse::<usize>().ok())
        {
            let mut components = value.split_ascii_whitespace().map(str::parse::<u8>);
            if let (Some(entry), Some(Ok(r)), Some(Ok(g)), Some(Ok(b))) = (
                palette.get_mut(index),
                components.next(),
                components.next(),
                components.next(),
            ) {
                entry.color = Some([r, g, b]);
            }
        }
    }
}

fn read_audio(bytes: &[u8], prefix: &str, meta: &mut crate::ProjectMeta) {
    let mut tracks = std::collections::BTreeMap::new();
    for (section, key, value) in ini(bytes) {
        let Some(index) = section
            .strip_prefix(prefix)
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if matches!(
            key,
            "filepath"
                | "offset"
                | "volume"
                | "mute"
                | "envelopein"
                | "envelopein2"
                | "envelopeout"
                | "envelopeout2"
        ) {
            let track = tracks
                .entry(index)
                .or_insert_with(std::collections::BTreeMap::new);
            track.insert("track".to_owned(), section.to_owned());
            track.insert(key.to_owned(), value.to_owned());
        }
    }
    meta.audio.extend(
        tracks
            .into_values()
            .filter(|t| t.get("filepath").is_some_and(|p| !p.is_empty())),
    );
}

fn read_camera(bytes: &[u8], frames: u32) -> Vec<crate::CameraKey> {
    let config: std::collections::BTreeMap<_, _> = ini(bytes)
        .filter(|(s, _, _)| *s == "cameradata")
        .map(|(_, k, v)| (k, v))
        .collect();
    let count = config
        .get("pathcount")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    if count > 10000 {
        return Vec::new();
    }
    let mut points = Vec::with_capacity(count);
    for i in 0..count {
        let field = |k: &str| {
            config
                .get(format!("mpoints-{i}-{k}").as_str())
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|x| x.is_finite())
        };
        if let (Some(x), Some(y), Some(rotation), Some(zoom)) = (
            field("x"),
            field("y"),
            field("rotation"),
            field("zoomfactor").filter(|z| *z > 0.0),
        ) {
            points.push(crate::CameraKey {
                x,
                y,
                rotation,
                zoom,
                ..Default::default()
            });
        }
    }
    // TVPaint's linear path is parameterized by weighted segment length,
    // not by a key number. Nonlinear speed profiles remain approximate.
    let segments = points.len().saturating_sub(1);
    let mut previous = 0.0;
    let mut sum = 0.0;
    for i in 1..points.len() {
        let distance = (points[i].x - points[i - 1].x).hypot(points[i].y - points[i - 1].y);
        sum += distance + (segments - 1) as f64 * previous;
        previous = distance;
        points[i].frame = sum;
    }
    for (i, point) in points.iter_mut().enumerate().skip(1) {
        let t = if sum > 0. && sum.is_finite() {
            point.frame / sum
        } else {
            i as f64 / segments as f64
        };
        point.frame = t * f64::from(frames.saturating_sub(1));
    }
    points
}

pub(crate) fn decode_at(
    input: &[u8],
    index: usize,
    progress: &dyn Fn(usize, usize),
) -> Result<Document> {
    let root = section(input, 0x3384780e)?;
    let clip = *clip_list(root)?
        .get(index)
        .ok_or("Invalid TVPaint clip index")?;
    let project = kv_pairs(section(root, 0x3385553a)?)?;
    let header = clip_header(clip)?;
    let mut meta = crate::ProjectMeta {
        name: header.get("Name").cloned().unwrap_or_default(),
        dpi: project
            .get("DPI")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.)
            .unwrap_or(72.),
        ..Default::default()
    };
    for mark in ["MarkIn", "MarkOut"] {
        if header.get(mark).is_some_and(|s| s == "1") {
            if let Some(frame) = header
                .get(&format!("{mark}Position"))
                .and_then(|s| s.parse().ok())
            {
                meta.markers.push((frame, mark.to_string()));
            }
        }
    }
    let mut palette = vec![crate::LayerMeta::default(); 33];
    for project_ini in sections(root, 0x338e0aea)? {
        read_palette(project_ini, &mut palette);
    }
    for sound in sections(root, 0x04566928)? {
        read_audio(sound, "sound+", &mut meta);
    }
    let mut indices = Vec::new();
    let mut config = &[][..];
    let mut body = section(clip, 0x33871154)?;
    if take(&mut body, 4)? != b"FORM" {
        return Err("Missing TVPP FORM".into());
    }
    let length = word(&mut body)?;
    let mut form = take(&mut body, length)?;
    if take(&mut form, 4)? != b"TVPP" {
        return Err("Unsupported TVPP FORM".into());
    }
    let mut size = None;
    let mut channels = None;
    let mut layers = Vec::new();
    let mut name = String::new();
    let mut fps = 24.;
    let mut frames = 1;
    let mut previous = Vec::new();
    let mut expected = 0;
    let mut awaiting_result = false;
    while !form.is_empty() {
        let tag = take(&mut form, 4)?;
        let len = word(&mut form)?;
        let mut chunk = take(&mut form, len)?;
        take(&mut form, len % 2)?;
        progress(length - form.len(), length);
        match tag {
            b"DLOC" => {
                let dimensions = word(&mut chunk)?;
                size = Some((dimensions >> 16, dimensions & 65535));
            }
            b"DPEL" => channels = Some(channel_order(chunk)?),
            b"FRAT" => fps = word(&mut chunk)? as f64 / 1000.,
            b"LNAM" | b"LNAW" => {
                name = String::from_utf8_lossy(chunk.split(|&v| v == 0).next().unwrap_or_default())
                    .into_owned()
            }
            b"LRHD" | b"LRSH" => {
                let header = take(&mut chunk, 64)?;
                let start = word(&mut &header[4..])? as u32;
                expected = word(&mut &header[12..])?.max(1);
                if start > 100_000 || expected > 100_000 || layers.len() >= 10_000 {
                    return Err("TVPP timeline too large".into());
                }
                frames = frames.max(start + expected as u32);
                let (w, h) = size.ok_or("Missing TVPP dimensions")?;
                if w == 0 || h == 0 || w * h > 32_000_000 {
                    return Err("Invalid TVPP dimensions".into());
                }
                previous = vec![0; w * h * 4];
                indices.push(u16::from_be_bytes([header[56], header[57]]) as usize);
                layers.push(Layer {
                    meta: crate::LayerMeta {
                        locked: header[31] & 16 != 0,
                        post: u16::from_be_bytes([header[44], header[45]]),
                        pre: u16::from_be_bytes([header[52], header[53]]),
                        ..Default::default()
                    },
                    name: std::mem::take(&mut name),
                    start,
                    visible: header[31] & 1 == 0,
                    opacity: header[19],
                    blend: word(&mut &header[60..])? as u32,
                    exposures: Vec::new(),
                    cels: Vec::new(),
                });
                awaiting_result = tag == b"LRSH";
            }
            b"LRSR" => awaiting_result = false,
            b"FCFG" => config = chunk,
            b"IMRK" => {
                for record in chunk.chunks_exact(12).take(100_000) {
                    let mut record = record;
                    let layer = word(&mut record)?;
                    let frame = word(&mut record)? as u32;
                    let color = word(&mut record)?;
                    meta.markers
                        .push((frame, format!("TVPP IMRK {layer} {color}")));
                }
            }
            b"LEXT" => {
                let layer = layers.last_mut().ok_or("Missing TVPP layer")?;
                read_names(layer, chunk);
                if layer.exposures.len() != expected {
                    return Err(format!(
                        "Incomplete TVPaint exposures for {}: {} of {expected}",
                        layer.name,
                        layer.exposures.len()
                    ));
                }
            }
            b"ZCHK" | b"DBOD" | b"SRAW" if !awaiting_result => {
                let decoded;
                let (kind, data) = if tag == b"ZCHK" {
                    decoded = decompress(chunk)?;
                    (&decoded[..4], &decoded[8..])
                } else {
                    (tag, chunk)
                };
                if matches!(kind, b"DBOD" | b"SRAW") {
                    let layer = layers.last_mut().ok_or("Missing TVPP layer header")?;
                    drawing(
                        layer,
                        data,
                        kind == b"DBOD",
                        size.ok_or("Missing DLOC")?,
                        channels.ok_or("Missing DPEL")?,
                        &mut previous,
                    )?;
                }
            }
            _ => (),
        }
    }
    let (w, h) = size.ok_or("Missing TVPP dimensions")?;
    if layers.is_empty() || layers.iter().any(|l| l.exposures.is_empty()) {
        return Err("No TVPaint drawings".into());
    }
    read_palette(config, &mut palette);
    for (layer, index) in layers.iter_mut().zip(indices) {
        if index != 0 {
            if let Some(entry) = palette.get(index) {
                layer.meta.color = entry.color;
                layer.meta.group.clone_from(&entry.group);
            }
        }
    }
    read_audio(config, "audio+", &mut meta);
    meta.camera = read_camera(config, frames);
    let current = ini(config)
        .find_map(|(s, k, v)| {
            if (s, k) == ("info", "userposition") {
                v.parse::<u32>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0)
        .min(frames - 1);
    Ok(Document {
        meta,
        width: w as u32,
        height: h as u32,
        fps,
        frames,
        current,
        layers,
    })
}
