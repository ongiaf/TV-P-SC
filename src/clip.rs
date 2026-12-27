//! Export one animation folder per TVPaint track. Children are distinct drawings,
//! not one layer per frame. Holds have no key and references reuse the same child.
use crate::{Cel, ClipMode, Document, Exposure, Layer};
use csp_format::{edit::NewLayer, ClipFile, LayerKind, NewCanvas};

fn failure(error: impl std::fmt::Display) -> String {
    format!("CLIP: {error}")
}

fn properties(file: &ClipFile, id: i64, layer: &Layer, folder: bool) -> Result<(), String> {
    let blend = match layer.blend {
        0 => 0,
        3 => 4,
        4 => 9,
        7 => 11,
        8 => 5,
        9 => 2,
        10 => 8,
        15 => 21,
        16 => 36,
        17 => 14,
        20 => 16,
        21 => 15,
        25 => 1,
        26 => 7,
        5 => 25,
        6 => 23,
        18 => 10,
        19 => 3,
        24 => 5,
        27 => 26,
        28 => 24,
        29 => 14,
        30 => 0,
        other => {
            return Err(format!(
                "Unsupported TVPaint blend mode {other} on {}",
                layer.name
            ))
        }
    };
    let color = layer.meta.color;
    let [r, g, b] = color.unwrap_or_default().map(|x| i64::from(x) * 0x01010101);
    file.database()
        .execute(
            "UPDATE Layer SET LayerVisibility=?1, LayerOpacity=?2, LayerComposite=?3,
             LayerFolder=?4, LayerLock=?5, LayerClip=?6, LayerUsePaletteColor=?7,
             LayerPaletteRed=?8, LayerPaletteGreen=?9, LayerPaletteBlue=?10 WHERE MainId=?11",
            (
                layer.visible,
                (u32::from(layer.opacity) * 256 + 127) / 255,
                blend,
                if folder { 17 } else { 0 },
                layer.meta.locked,
                layer.meta.clipping,
                color.is_some(),
                r,
                g,
                b,
                id,
            ),
        )
        .map_err(failure)?;
    Ok(())
}

fn raster(file: &mut ClipFile, parent: i64, name: &str, cel: Option<&Cel>) -> Result<i64, String> {
    let id = file
        .add_layer(parent, NewLayer::Raster, name)
        .map_err(failure)?;
    if let Some(c) = cel.filter(|c| c.width > 0) {
        // Keep the canvas-sized pyramid allocated by add_layer. CSP regenerates
        // unstored lower levels from the base, including transparent margins.
        let mipmap = file.layers.get(id).ok_or("Missing cel")?.render_mipmap;
        let base = file
            .mipmap(mipmap)
            .map_err(failure)?
            .and_then(|m| m.levels.first().map(|l| l.offscreen))
            .ok_or("Missing cel pyramid")?;
        let mut surface = file
            .offscreen(base)
            .map_err(failure)?
            .ok_or("Missing cel surface")?;
        let data = canvas_blocks(c, surface.parameter)?;
        surface.attribute.set_block_sizes(&data.record_sizes());
        file.set_offscreen(base, &surface.attribute, Some(&data))
            .map_err(failure)?;
    }
    Ok(id)
}

// Cel pixels are tightly cropped. Map them onto the original tile grid without
// scanning the whole canvas for each drawing. Color tiles store alpha then BGRX.
fn canvas_blocks(
    cel: &Cel,
    p: csp_format::offscreen::Parameter,
) -> Result<csp_format::offscreen::BlockData, String> {
    use csp_format::offscreen::{BlockData, PixelKind, BLOCK_SIZE};
    let x = u32::try_from(cel.x).map_err(failure)?;
    let y = u32::try_from(cel.y).map_err(failure)?;
    if p.kind() != PixelKind::Color
        || x > p.width
        || y > p.height
        || cel.width > p.width - x
        || cel.height > p.height - y
    {
        return Err("Invalid CLIP drawing bounds or pixel layout".into());
    }
    let pixels = cel.pixels()?;
    let mut blocks = vec![None; p.block_count()];
    for (row, line) in pixels.chunks_exact(cel.width as usize * 4).enumerate() {
        let cy = y + row as u32;
        let mut cx = x;
        while cx < x + cel.width {
            let index = (cy / BLOCK_SIZE * p.blocks_x + cx / BLOCK_SIZE) as usize;
            let count = (BLOCK_SIZE - cx % BLOCK_SIZE).min(x + cel.width - cx);
            let start = ((cx - x) * 4) as usize;
            let span = &line[start..start + count as usize * 4];
            let first = ((cy % BLOCK_SIZE) * BLOCK_SIZE + cx % BLOCK_SIZE) as usize;
            for (offset, pixel) in span.chunks_exact(4).enumerate() {
                if pixel[3] == 0 {
                    continue;
                }
                let block = blocks[index].get_or_insert_with(|| vec![0; p.block_bytes()]);
                let pos = first + offset;
                block[pos] = pixel[3];
                let bgr = p.image_offset as usize + pos * 4;
                block[bgr..bgr + 3].copy_from_slice(&[pixel[2], pixel[1], pixel[0]]);
            }
            cx += count;
        }
    }
    BlockData::from_raw_blocks(&blocks, p.block_bytes()).map_err(failure)
}

pub(crate) fn encode(
    doc: &Document,
    mode: ClipMode,
    progress: &dyn Fn(usize),
) -> Result<Vec<u8>, String> {
    let mut file = ClipFile::create(&NewCanvas {
        width: doc.width,
        height: doc.height,
        resolution: if doc.meta.dpi > 0. { doc.meta.dpi } else { 72. },
        paper: None,
        layer_name: "Layer".into(),
    })
    .map_err(failure)?;
    let root = file.canvas.root_folder;
    let initial = file
        .layers
        .flatten()
        .into_iter()
        .find(|(l, _)| l.kind == LayerKind::Raster)
        .ok_or("Missing initial raster")?
        .0
        .main_id;
    file.remove_layer(initial).map_err(failure)?;
    let camera = if mode == ClipMode::Full
        && doc.meta.camera.iter().any(|key| {
            key.x != doc.width as f64 / 2.
                || key.y != doc.height as f64 / 2.
                || key.rotation != 0.
                || key.zoom != 1.
        }) {
        let id = file
            .add_layer(root, NewLayer::Folder, "Camera")
            .map_err(failure)?;
        file.database()
            .execute(
                "UPDATE Layer SET LayerType=512, LayerFolder=17 WHERE MainId=?1",
                [id],
            )
            .map_err(failure)?;
        Some(id)
    } else {
        None
    };
    let mut tracks = Vec::new();
    // TVPaint color groups are palette tags, not compositing folders.
    let parent = camera.unwrap_or(root);
    for (i, layer) in doc.layers.iter().rev().enumerate() {
        if doc.frames == 1 {
            let id = raster(&mut file, parent, &layer.name, layer.cels.first())?;
            properties(&file, id, layer, false)?;
            progress(i + 1);
            continue;
        }
        let folder = file
            .add_layer(parent, NewLayer::Folder, &layer.name)
            .map_err(failure)?;
        properties(&file, folder, layer, true)?;
        let mut keys = Vec::with_capacity(doc.frames as usize);
        let exposures = layer.timeline(doc.frames)?;
        let mut names = Vec::new();
        let mut reserved = std::collections::HashSet::from(["Blank".to_string()]);
        if exposures.contains(&Exposure::Blank) {
            raster(&mut file, folder, "Blank", None)?;
        }
        for (i, cel) in layer.cels.iter().enumerate() {
            let base = if cel.name.is_empty() {
                (i + 1).to_string()
            } else {
                cel.name.clone()
            };
            let mut name = base.clone();
            let mut suffix = 2;
            while !reserved.insert(name.clone()) {
                name = format!("{base}-{suffix}");
                suffix += 1;
            }
            raster(&mut file, folder, &name, Some(cel))?;
            names.push(name);
        }
        for (frame, exposure) in exposures.iter().enumerate() {
            let name = match exposure {
                Exposure::Hold if frame > 0 => continue,
                Exposure::Hold => "Blank".to_owned(),
                Exposure::Blank => "Blank".to_owned(),
                Exposure::Cel(i) => names[*i].clone(),
            };
            keys.push((frame as i64, name));
        }
        if keys.first().map(|(frame, _)| *frame) != Some(0) {
            return Err(format!(
                "{}: timeline has no frame-zero exposure",
                layer.name
            ));
        }
        tracks.push((folder, keys));
        progress(i + 1);
    }
    file.reload().map_err(failure)?;
    if !tracks.is_empty()
        || camera.is_some()
        || (mode == ClipMode::Full && !doc.meta.markers.is_empty())
        || doc.meta.onion.is_some()
    {
        crate::clip_timeline::install(&mut file, doc, &tracks, camera, mode)?;
    }
    if !doc.meta.icc.is_empty() {
        file.database()
            .execute("UPDATE Canvas SET CanvasSrcProfile=?1", [&doc.meta.icc])
            .map_err(failure)?;
    }
    file.database()
        .execute(
            "UPDATE Layer SET LayerSelect=1 WHERE MainId=(SELECT CanvasCurrentLayer FROM Canvas)",
            [],
        )
        .map_err(failure)?;
    file.update_preview().map_err(failure)?;
    let bytes = file.to_bytes().map_err(failure)?;
    drop(file);
    let reopened = ClipFile::from_bytes(bytes.clone()).map_err(failure)?;
    if !reopened.layers.unreachable.is_empty() {
        return Err("CLIP layer tree verification failed".into());
    }
    if !tracks.is_empty() || camera.is_some() {
        let animation = reopened
            .animation()
            .map_err(failure)?
            .ok_or("Missing CLIP animation")?;
        let timeline = animation
            .current_timeline()
            .ok_or("Missing CLIP timeline")?;
        if timeline.tracks.len() != tracks.len() + usize::from(camera.is_some())
            || timeline.end_frame != f64::from(doc.frames)
            || timeline.frame_rate != doc.fps
        {
            return Err("Incorrect CLIP timeline".into());
        }
        if let Some(id) = camera {
            let clip = timeline
                .track_for_layer(id)
                .and_then(|t| t.clip.as_ref())
                .ok_or("Missing camera track")?;
            for key in &doc.meta.camera {
                let t = timeline.ticks(key.frame);
                for (kind, axis, value) in [
                    ("ImagePosition", Some("X"), key.x),
                    ("ImagePosition", Some("Y"), key.y),
                    ("ImageRotation", None, -key.rotation),
                    ("ImageScale", None, key.zoom * 100.),
                ] {
                    if clip
                        .value(kind, axis, t)
                        .is_none_or(|v| (v - value).abs() > 0.001)
                    {
                        return Err("Camera key mismatch".into());
                    }
                }
            }
        }
        for (id, keys) in tracks {
            let curve = timeline
                .track_for_layer(id)
                .and_then(|t| t.clip.as_ref())
                .and_then(|c| c.curve("ImageCelName", None))
                .ok_or("Missing CLIP exposure curve")?;
            if curve.keys.len() != keys.len()
                || curve.keys.iter().zip(keys).any(|(k, (f, name))| {
                    k.tag.as_deref() != Some(name.as_str())
                        || (k.frame - timeline.ticks(f as f64)).abs() > 0.001
                })
            {
                return Err(format!("Incorrect CLIP exposures for {id}"));
            }
        }
    }
    Ok(bytes)
}
