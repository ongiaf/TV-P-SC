//! Read the selected CSP timeline. A cel folder becomes one track when possible;
//! complex drawings keep separate tracks gated by their enclosing cel selection.
use crate::animation::{CameraKey, LayerMeta, ProjectMeta};
use crate::{Cel, Document, Exposure, Layer, Raster};
use csp_format::{
    animation::{Animation, FrameState, Timeline},
    model::LayerNode,
    render, ClipFile, LayerKind,
};
use std::collections::{HashMap, HashSet};

fn failure(e: csp_format::Error) -> String {
    format!("CLIP: {e}")
}

fn project_meta(
    file: &ClipFile,
    anim: Option<&Animation>,
    timeline: Option<&Timeline>,
) -> ProjectMeta {
    let mut meta = ProjectMeta {
        name: timeline
            .map(|t| t.name.clone())
            .or_else(|| file.project.name.clone())
            .unwrap_or_default(),
        dpi: file.canvas.resolution,
        icc: file
            .canvas
            .row
            .blob("CanvasSrcProfile")
            .unwrap_or_default()
            .to_vec(),
        ..Default::default()
    };
    if let Some(t) = timeline {
        meta.markers = t
            .labels
            .iter()
            .chain(t.tracks.iter().flat_map(|t| &t.labels))
            .filter(|l| l.frame.is_finite() && l.frame >= 0.)
            .map(|l| (l.frame.round() as u32, l.name.clone()))
            .collect();
        meta.markers.sort_by_key(|m| m.0);
        let fps = t.frame_rate.max(1e-9);
        for track in &t.tracks {
            if track.kind != csp_format::animation::TrackKind::Camera {
                continue;
            }
            let Some(clip) = &track.clip else { continue };
            let mut motions = Vec::new();
            for curve in &clip.curves {
                if matches!(
                    curve.kind.as_str(),
                    "ImagePosition" | "ImageRotation" | "ImageScale"
                ) {
                    motions.extend(curve.keys.iter().map(|key| key.frame));
                }
            }
            motions.sort_by(f64::total_cmp);
            motions.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
            for motion in motions {
                let ticks = clip.time_at(motion);
                let frame = ticks * fps / 60.0;
                if !frame.is_finite() || frame < 0.0 {
                    continue;
                }
                let center = [
                    file.canvas.width_px as f64 / 2.0,
                    file.canvas.height_px as f64 / 2.0,
                ];
                let x = clip
                    .value("ImagePosition", Some("X"), ticks)
                    .unwrap_or(center[0]);
                let y = clip
                    .value("ImagePosition", Some("Y"), ticks)
                    .unwrap_or(center[1]);
                let rotation = -clip.value("ImageRotation", None, ticks).unwrap_or(0.0);
                let zoom =
                    (clip.value("ImageScale", None, ticks).unwrap_or(100.0) / 100.0).max(1e-9);
                if [x, y, rotation, zoom].iter().all(|value| value.is_finite()) {
                    meta.camera.push(CameraKey {
                        frame,
                        x,
                        y,
                        rotation,
                        zoom,
                    });
                }
            }
        }
        meta.camera.sort_by(|a, b| a.frame.total_cmp(&b.frame));
        meta.camera
            .dedup_by(|a, b| (a.frame - b.frame).abs() < 1e-6);
    }
    if let Some(onion) = anim
        .and_then(|a| a.onion_skin.as_ref())
        .filter(|o| o.enabled)
    {
        meta.onion = Some((onion.previous.max(0) as u32, onion.next.max(0) as u32));
    }
    // A CSP camera applies only to its subtree. It is baked while rendering that
    // subtree; exporting a second, global camera would move those pixels twice.
    meta
}

fn layer_meta(node: &LayerNode, parents: &[&LayerNode]) -> LayerMeta {
    let l = &node.layer;
    LayerMeta {
        locked: l.locked || parents.iter().any(|p| p.layer.locked),
        group: parents.iter().map(|p| p.layer.name.clone()).collect(),
        color: if l.row.truthy("LayerUsePaletteColor") {
            l.color("LayerPalette")
        } else {
            None
        },
        clipping: l.clipping,
        ..Default::default()
    }
}

// Closest TVPaint blend operations; non-separable HSV/HSL modes and different
// handling of partially transparent pixels are not numerically identical.
fn blend(mode: i64) -> u32 {
    match mode {
        1 | 6 => 25,
        2 => 9,
        3 => 19,
        4 => 3,
        5 => 8,
        7 | 13 => 26,
        8 => 10,
        9 => 4,
        10 => 18,
        11 | 12 => 7,
        14 => 17,
        15 => 21,
        16 => 20,
        21 => 15,
        23 => 6,
        24 => 28,
        25 => 5,
        26 => 27,
        36 => 16,
        _ => 0,
    }
}

fn sparse_pixels(file: &ClipFile, node: &LayerNode) -> Result<Cel, String> {
    let layer = &node.layer;
    let (w, h) = (file.canvas.width_px as i64, file.canvas.height_px as i64);
    let mut bounds = (w, h, 0, 0);
    for (x0, y0, x1, y1) in file.stored_pixel_boxes(layer).map_err(failure)? {
        bounds = (
            bounds.0.min(x0.max(0)),
            bounds.1.min(y0.max(0)),
            bounds.2.max(x1.min(w)),
            bounds.3.max(y1.min(h)),
        );
    }
    if bounds.0 >= bounds.2 || bounds.1 >= bounds.3 {
        bounds = (0, 0, 1, 1);
    }
    let image = file.layer_pixels_in_box(layer, bounds).map_err(failure)?;
    Cel::new(
        Raster {
            width: image.width,
            height: image.height,
            rgba: image.pixels,
        },
        bounds.0,
        bounds.1,
    )
}

/// Only include visual state in the cache key, not the frame number. An
/// unchanged pose or a return to an earlier pose reuses its stored drawing.
#[derive(Clone, Hash, PartialEq, Eq, Default)]
struct Pose {
    drawing: i64,
    changes: Vec<(i64, [u64; 6], Option<i64>)>,
    selections: Vec<(i64, Option<i64>)>,
}

impl Pose {
    fn record(&mut self, state: &FrameState, id: i64) {
        if let Some(t) = state.transforms.get(&id) {
            self.changes
                .push((id, t.map.0.map(f64::to_bits), t.opacity));
        }
        if let Some(map) = state.cameras.get(&id) {
            self.changes.push((id, map.0.map(f64::to_bits), None));
        }
    }
}

/// Keep the original layer row (including TimeLineOriginalMipmap) but not its
/// children. Only masked folders, transforms and cameras require a wrapper.
fn isolated(node: &LayerNode, children: Vec<LayerNode>) -> LayerNode {
    let mut layer = node.layer.clone();
    layer.visible = true;
    layer.opacity = 256;
    layer.blend = 0;
    layer.clipping = false;
    LayerNode { layer, children }
}

fn pixels(
    file: &mut ClipFile,
    node: &LayerNode,
    parents: &[&LayerNode],
    bases: &[&LayerNode],
    state: &FrameState,
) -> Result<Cel, String> {
    let affected = |n: &LayerNode| {
        let l = &n.layer;
        (l.mask_enabled && l.has_mask())
            || state.transforms.contains_key(&l.main_id)
            || state.cameras.contains_key(&l.main_id)
    };
    if node.layer.kind == LayerKind::Raster
        && !affected(node)
        && !parents.iter().any(|p| affected(p))
        && bases.is_empty()
    {
        return sparse_pixels(file, node);
    }
    let mut leaf = isolated(node, node.children.clone());
    // frame_state hides all non-selected cel siblings. We have already gated
    // their exposures, and a hidden unassigned cel must still be editable.
    let mut frame = state.clone();
    let leaf_id = node.layer.main_id;
    frame.hidden.remove(&leaf_id);
    let mut wrappers = 0;
    for p in parents.iter().rev().filter(|p| affected(p)) {
        let id = p.layer.main_id;
        if let Some(map) = state.cameras.get(&id) {
            frame.cameras.insert(id, *map);
        }
        // CSP's renderer applies affine geometry to leaves, not ordinary
        // folders. Compose folder motion into the leaf in inner-to-outer order.
        if let Some(t) = state.transforms.get(&id).copied() {
            frame.transforms.insert(id, t);
            if t.map != csp_format::animation::Affine::IDENTITY {
                let transform = frame.transforms.entry(node.layer.main_id).or_insert(
                    csp_format::animation::LayerTransform {
                        map: csp_format::animation::Affine::IDENTITY,
                        opacity: None,
                    },
                );
                transform.map = t.map.then_after(&transform.map);
            }
        }
        leaf = isolated(p, vec![leaf]);
        wrappers += 1;
    }
    let pixels = u64::from(file.canvas.width_px) * u64::from(file.canvas.height_px);
    if (wrappers + 3) * pixels > 160_000_000 {
        return Err("CLIP masked/animated folder nesting exceeds render budget".into());
    }
    file.layers.root.children = vec![leaf];
    let (mut image, _) = render::render_frame(file, &frame, Default::default()).map_err(failure)?;
    // Keep clipping siblings editable. Bake the nearest non-clipped sibling's
    // alpha instead of compositing the entire stack into one drawing.
    for base in bases {
        let mut depth = 0;
        base.walk(0, &mut |_, d| depth = depth.max(d));
        if (depth as u64 + 3) * pixels > 160_000_000 {
            return Err("CLIP clipping base exceeds render budget".into());
        }
        let mut source = (*base).clone();
        source.layer.clipping = false;
        source.layer.blend = 0;
        file.layers.root.children = vec![source];
        let (mask, _) = render::render_frame(file, state, Default::default()).map_err(failure)?;
        for (dst, src) in image
            .pixels
            .chunks_exact_mut(4)
            .zip(mask.pixels.chunks_exact(4))
        {
            dst[3] = ((u16::from(dst[3]) * u16::from(src[3]) + 127) / 255) as u8;
        }
    }
    Cel::new(
        Raster {
            width: image.width,
            height: image.height,
            rgba: image.pixels,
        },
        0,
        0,
    )
}

struct Import<'a> {
    progress: &'a dyn Fn(usize, usize),
    visited: usize,
    file: &'a mut ClipFile,
    states: Vec<FrameState>,
    layers: Vec<Layer>,
    keyframes: HashMap<i64, HashSet<usize>>,
    opacity_animated: HashSet<i64>,
    render_cache: HashMap<Pose, Cel>,
}

impl Import<'_> {
    fn visit<'n>(
        &mut self,
        siblings: &'n [LayerNode],
        active: &[bool],
        parents: &mut Vec<&'n LayerNode>,
        bases: &mut Vec<&'n LayerNode>,
    ) -> Result<(), String> {
        let parent = parents.last().map(|n| n.layer.main_id);
        for (index, node) in siblings.iter().enumerate().rev() {
            let l = &node.layer;
            let base = l
                .clipping
                .then(|| siblings[..index].iter().rev().find(|s| !s.layer.clipping))
                .flatten();
            if let Some(b) = base {
                bases.push(b);
            }
            let mask: Vec<_> = self
                .states
                .iter()
                .zip(active)
                .map(|(s, &on)| {
                    on && !s.hidden.contains(&l.main_id)
                        && parent
                            .and_then(|id| s.cels.get(&id))
                            .is_none_or(|cel| *cel == Some(l.main_id))
                        && (!l.clipping || base.is_some())
                })
                .collect();
            let animated =
                l.row.truthy("AnimationFolder") || self.states[0].cels.contains_key(&l.main_id);
            // Every animation folder is one exported layer. Its child papers,
            // including nested folders, remain cels of that layer; `pixels`
            // rasterizes the selected child subtree without creating sibling
            // output layers.
            if animated {
                self.track(node, true, &mask, parents, bases)?;
            } else if l.kind.is_folder() || !node.children.is_empty() {
                parents.push(node);
                self.visit(&node.children, &mask, parents, bases)?;
                parents.pop();
            } else if l.kind != LayerKind::StoryInfo {
                self.track(node, false, &mask, parents, bases)?;
            }
            if base.is_some() {
                bases.pop();
            }
            self.visited += if animated { 1 + node.children.len() } else { 1 };
            (self.progress)(self.visited, self.file.layers.layers.len());
        }
        Ok(())
    }

    fn track<'n>(
        &mut self,
        node: &'n LayerNode,
        animated: bool,
        active: &[bool],
        parents: &[&'n LayerNode],
        bases: &[&LayerNode],
    ) -> Result<(), String> {
        let l = &node.layer;
        let mut path = parents.to_vec();
        if animated {
            path.push(node);
        }
        let ancestry = parents.iter().copied().chain(std::iter::once(node));
        let visible = ancestry.clone().all(|n| n.layer.visible);
        let opacity = ancestry.clone().fold(255_i64, |a, n| {
            if self.opacity_animated.contains(&n.layer.main_id) {
                a
            } else {
                (a * n.layer.opacity.clamp(0, 256) + 128) / 256
            }
        }) as u8;
        let blend = blend(l.blend);
        let mut cels = Vec::new();
        let mut exposures = Vec::with_capacity(active.len());
        let mut assigned = HashSet::new();
        let mut pose_indices: HashMap<Pose, Option<usize>> = HashMap::new();
        let mut last = None;
        let drawings: HashMap<_, _> = node.children.iter().map(|c| (c.layer.main_id, c)).collect();
        // For a sublayer of a complex drawing, use the closest enclosing
        // animation paper's name, not the individual brush layer's label.
        let paper = parents
            .iter()
            .rposition(|p| self.states[0].cels.contains_key(&p.layer.main_id))
            .map(|i| parents.get(i + 1).copied().unwrap_or(node));
        let cel_name = |drawing: &LayerNode| {
            if animated {
                drawing
            } else {
                paper.unwrap_or(drawing)
            }
            .layer
            .name
            .clone()
        };
        for (f, state) in self.states.iter().enumerate() {
            let drawing = if !active[f] {
                None
            } else if animated {
                state
                    .cels
                    .get(&l.main_id)
                    .copied()
                    .flatten()
                    .and_then(|id| drawings.get(&id).copied())
            } else {
                Some(node)
            };
            let shown = if let Some(child) = drawing {
                let id = child.layer.main_id;
                assigned.insert(id);
                let mut pose = Pose {
                    drawing: id,
                    ..Default::default()
                };
                for n in path.iter().copied().chain(std::iter::once(child)) {
                    pose.record(state, n.layer.main_id);
                }
                for base in bases {
                    base.walk(0, &mut |n, _| {
                        let id = n.layer.main_id;
                        pose.record(state, id);
                        if let Some(cel) = state.cels.get(&id) {
                            pose.selections.push((id, *cel));
                        }
                        if state.hidden.contains(&id) {
                            pose.selections.push((id, None));
                        }
                    });
                }
                if let Some(index) = pose_indices.get(&pose).copied() {
                    index.map(|index| {
                        assigned.insert(id);
                        index
                    })
                } else {
                    let cel = if let Some(cached) = self.render_cache.get(&pose).cloned() {
                        cached
                    } else {
                        let mut cel = pixels(self.file, child, &path, bases, state)?;
                        cel.name = cel_name(child);
                        self.render_cache.insert(pose.clone(), cel.clone());
                        cel
                    };
                    let blank = animated && child.layer.name == "Blank" && cel.width == 0;
                    let index = if blank {
                        None
                    } else {
                        let index = cels.len();
                        cels.push(cel);
                        Some(index)
                    };
                    pose_indices.insert(pose, index);
                    index
                }
            } else {
                None
            };
            let key = ancestry.clone().any(|n| {
                self.keyframes
                    .get(&n.layer.main_id)
                    .is_some_and(|set| set.contains(&f))
            });
            exposures.push(if f > 0 && last == shown && !(key && active[f]) {
                Exposure::Hold
            } else {
                shown.map_or(Exposure::Blank, Exposure::Cel)
            });
            last = shown;
        }
        let mut start = 0;
        if !animated {
            if let Some(first) = active.iter().position(|&v| v) {
                start = first;
                if let Some(end) = active.iter().rposition(|&v| v) {
                    exposures.truncate(end + 1);
                }
                exposures.drain(..start);
            } else {
                let mut cel = pixels(self.file, node, parents, bases, &self.states[0])?;
                cel.name = cel_name(node);
                cels.push(cel);
                exposures[0] = Exposure::Cel(0);
            }
        }
        self.layers.push(Layer {
            name: l.name.clone(),
            meta: layer_meta(node, parents),
            visible: visible && (animated || !assigned.is_empty()),
            opacity,
            blend,
            start: start as u32,
            exposures,
            cels,
        });
        return Ok(());
    }
}

// Read back native layer pixels before camera projection. Camera track
// integrity is checked separately by the CLIP writer.
pub(crate) fn read(
    input: &[u8],
    index: usize,
    bake_camera: bool,
    progress: &dyn Fn(usize, usize),
) -> Result<Document, String> {
    let mut file = ClipFile::from_bytes(input.to_vec()).map_err(failure)?;
    let (width, height) = (file.canvas.width_px, file.canvas.height_px);
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 32_000_000 {
        return Err("Invalid CLIP canvas".into());
    }
    let anim = file.animation().map_err(failure)?;
    let timeline = anim.as_ref().and_then(|a| a.timelines.get(index));
    if timeline.is_none() && (anim.is_some() || index != 0) {
        return Err(format!("No CLIP timeline at index {index}"));
    }
    let frames = timeline.map_or(1, |t| t.end_frame.ceil() as u32);
    let fps = timeline.map_or(24., |t| t.frame_rate);
    if !fps.is_finite()
        || fps <= 0.
        || frames == 0
        || frames > 100_000
        || frames as usize * file.layers.layers.len() > 10_000_000
    {
        return Err("Invalid or oversized CLIP timeline".into());
    }
    let current = timeline
        .map_or(0, |t| t.current_frame as u32)
        .min(frames - 1);
    let meta = project_meta(&file, anim.as_ref(), timeline);
    let mut keyframes = HashMap::new();
    if let Some(t) = timeline {
        for track in &t.tracks {
            if let (Some(id), Some(clip)) = (track.layer_id, &track.clip) {
                if let Some(curve) = clip.curve("ImageCelName", None) {
                    keyframes.insert(
                        id,
                        curve
                            .keys
                            .iter()
                            .map(|k| (clip.time_at(k.frame) * fps / 60.).round() as usize)
                            .collect(),
                    );
                }
            }
        }
    }
    let mut states = match anim {
        Some(a) => (0..frames)
            .map(|f| a.frame_state(&file, index, f as f64).map_err(failure))
            .collect::<Result<Vec<_>, _>>()?,
        None => vec![FrameState::default()],
    };
    // Keep camera curves in ProjectMeta. For CSP→TVP, callers may request
    // baked cel pixels; for TVP→CSP, the source pixels remain unprojected so
    // the exported CSP camera track is not applied twice.
    if !bake_camera {
        for state in &mut states {
            state.cameras.clear();
        }
    }
    let opacity_animated = states
        .iter()
        .flat_map(|s| &s.transforms)
        .filter_map(|(&id, t)| t.opacity.map(|_| id))
        .collect();
    let nodes = std::mem::take(&mut file.layers.root.children);
    let mut import = Import {
        progress,
        visited: 0,
        file: &mut file,
        states,
        layers: Vec::new(),
        keyframes,
        opacity_animated,
        render_cache: HashMap::new(),
    };
    import.visit(
        &nodes,
        &vec![true; frames as usize],
        &mut Vec::new(),
        &mut Vec::new(),
    )?;
    if import.layers.is_empty() {
        return Err("No convertible CLIP layers".into());
    }
    Ok(Document {
        meta,
        width,
        height,
        fps,
        frames,
        current,
        layers: import.layers,
    })
}
