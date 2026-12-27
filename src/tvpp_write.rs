use crate::{Document, Exposure, Raster};
use flate2::{write::ZlibEncoder, Compression};
use std::io::Write;

const ROOT_GUID: [u8; 16] = [
    0x33, 0x84, 0x78, 0x0e, 0xbc, 0x40, 0x11, 0xd7, 0x85, 0xaf, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const PROJECT_GUID: [u8; 16] = [
    0x33, 0x85, 0x55, 0x3a, 0xbc, 0x40, 0x11, 0xd7, 0x9e, 0x7c, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const SCENE_GUID: [u8; 16] = [
    0x33, 0x86, 0x31, 0xb2, 0xbc, 0x40, 0x11, 0xd7, 0x89, 0x6e, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const SCENE_HEADER_GUID: [u8; 16] = [
    0x33, 0x88, 0xda, 0x98, 0xbc, 0x40, 0x11, 0xd7, 0x94, 0xb1, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const CLIP_GUID: [u8; 16] = [
    0x33, 0x89, 0xb8, 0x46, 0xbc, 0x40, 0x11, 0xd7, 0x9e, 0xfe, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const CLIP_HEADER_GUID: [u8; 16] = [
    0x33, 0x87, 0xe3, 0x4a, 0xbc, 0x40, 0x11, 0xd7, 0x8e, 0xe6, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const CLIP_BODY_GUID: [u8; 16] = [
    0x33, 0x87, 0x11, 0x54, 0xbc, 0x40, 0x11, 0xd7, 0x80, 0xa4, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const THUMB_GUID: [u8; 16] = [
    0x33, 0x8a, 0x96, 0x08, 0xbc, 0x40, 0x11, 0xd7, 0x86, 0x05, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const THUMB_PIXELS_GUID: [u8; 16] = [
    0x33, 0x8b, 0x71, 0x54, 0xbc, 0x40, 0x11, 0xd7, 0x96, 0xa5, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const PREVIEW_GUID: [u8; 16] = [
    0x33, 0x8c, 0x4e, 0xe4, 0xbc, 0x40, 0x11, 0xd7, 0x88, 0x4a, 0x00, 0x10, 0x5a, 0xaf, 0xaa, 0xab,
];
const MAX_PIXELS: u64 = 32_000_000;
const SOUND_GUID: [u8; 16] = 0x04566928_2b9d_11d6_9d22_00105aafaaab_u128.to_be_bytes();
const CONFIG_GUID: [u8; 16] = 0x338e0aea_bc40_11d7_9dfe_00105aafaaab_u128.to_be_bytes();
const PANEL_GUID: [u8; 16] = 0x33fb9be6_bc40_11d7_8975_00105aafaaab_u128.to_be_bytes();
const USER_DATA: [u8; 16] = 0x588a9280_b5cb_4a0b_84b0_1b852747d9a1_u128.to_be_bytes();
const FRAME_DATA: [u8; 16] = 0xb2427e3f_511d_45fd_827e_49fc31668337_u128.to_be_bytes();

fn auid() -> String {
    let id = u128::from_be_bytes(csp_format::edit::new_uuid());
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        id >> 96,
        (id >> 80) as u16,
        (id >> 64) as u16,
        (id >> 48) as u16,
        id & 0xffff_ffff_ffff
    )
}

// Both TVPaint 11.7 reference files and the OpenTVP corpus include the
// project-level library, even when no media is attached. Use a fresh root.
fn empty_library() -> Vec<u8> {
    let root = auid();
    let ini = format!(
        "\u{feff}[{root}]\ncategory-count=0\nname=\nobject-count=0\n\n[main]\nroot={root}\n\n"
    );
    let tree = section(
        0xe5cadeac_124d_11db_9d2b_000f1f02191b_u128.to_be_bytes(),
        ini.into_bytes(),
    );
    let category = section(
        0xe5c9df8e_124d_11db_98f2_000f1f02191b_u128.to_be_bytes(),
        tree,
    );
    let header = section(
        0xe5cb5e68_124d_11db_8f2a_000f1f02191b_u128.to_be_bytes(),
        kv(&[("object-count", "0")]),
    );
    let categories = section(
        0xe5c920a8_124d_11db_9fd7_000f1f02191b_u128.to_be_bytes(),
        category,
    );
    let objects = section(
        0xe5c9607c_124d_11db_8935_000f1f02191b_u128.to_be_bytes(),
        Vec::new(),
    );
    section(
        0xe5c8e07a_124d_11db_8ce1_000f1f02191b_u128.to_be_bytes(),
        [header, categories, objects].concat(),
    )
}

pub(crate) fn encode(doc: &Document, progress: &dyn Fn(usize)) -> Result<Vec<u8>, String> {
    validate_dimensions(doc.width, doc.height)?;
    if doc.frames == 0 {
        return Err("TVPP document must have at least one frame".into());
    }
    let mut layer_data = Vec::new();
    let view = opening_view(doc)?;
    let mut palette = Vec::new();
    for (i, layer) in doc.layers.iter().enumerate() {
        let entry = (layer.meta.group.join(" / "), layer.meta.color);
        let group = if entry.0.is_empty() && entry.1.is_none() {
            0
        } else if let Some(i) = palette.iter().position(|p| p == &entry) {
            i + 1
        } else if palette.len() < 26 {
            palette.push(entry);
            palette.len()
        } else {
            0
        };
        layer_data.extend_from_slice(&encode_layer(layer, doc.width, doc.height, group as u16)?);
        progress(i + 1);
    }
    let thumb = thumbnail(doc, &view)?;
    let thumb_header = section(
        THUMB_GUID,
        kv(&[
            ("Height", &view.height.to_string()),
            ("Type", "0"),
            ("Width", &view.width.to_string()),
        ]),
    );
    let thumb_pixels = section(THUMB_PIXELS_GUID, thumb[6..].to_vec());
    let preview = section(PREVIEW_GUID, [thumb_header, thumb_pixels].concat());
    let groups = group_settings(&palette);
    let iff = clip_iff(doc, &layer_data, &thumb, &groups, &view)?;
    let clip_body = section(CLIP_BODY_GUID, iff);
    let mark_in = doc
        .meta
        .markers
        .iter()
        .find(|(_, name)| name == "MarkIn")
        .map_or(0, |(frame, _)| *frame)
        .min(doc.frames.saturating_sub(1));
    let mark_out = doc
        .meta
        .markers
        .iter()
        .find(|(_, name)| name == "MarkOut")
        .map_or_else(
            || doc.frames.saturating_sub(1),
            |(frame, _)| (*frame).min(doc.frames.saturating_sub(1)),
        );
    let has_mark_in = doc.meta.markers.iter().any(|(_, name)| name == "MarkIn");
    let has_mark_out = doc.meta.markers.iter().any(|(_, name)| name == "MarkOut");
    let clip_header = section(
        CLIP_HEADER_GUID,
        kv(&[
            (
                "Name",
                if doc.meta.name.is_empty() {
                    "Clip 0"
                } else {
                    &doc.meta.name
                },
            ),
            ("Hidden", "0"),
            ("MarkIn", if has_mark_in { "1" } else { "0" }),
            ("MarkInPosition", &mark_in.to_string()),
            ("MarkOut", if has_mark_out { "1" } else { "0" }),
            ("MarkOutPosition", &mark_out.to_string()),
            ("ColorIdx", "0"),
            ("Action", ""),
            ("ActionSize", "0.400000"),
            ("Dialog", ""),
            ("DialogSize", "0.400000"),
            ("Note", ""),
            ("NoteSize", "0.200000"),
        ]),
    );
    let clip = section(CLIP_GUID, [clip_header, clip_body].concat());
    let scene_header = section(
        SCENE_HEADER_GUID,
        kv(&[("Drawings", "1"), ("Name", "Shot 0")]),
    );
    let scene = section(SCENE_GUID, [scene_header, clip].concat());
    let fps = format!("{:.6}", doc.fps);
    let width = doc.width.to_string();
    let height = doc.height.to_string();
    let dpi = format!("{:.6}", if doc.meta.dpi > 0. { doc.meta.dpi } else { 72. });
    let project_name = if doc.meta.name.is_empty() {
        "TV[P]SC"
    } else {
        &doc.meta.name
    };
    let project = section(
        PROJECT_GUID,
        kv(&[
            ("Author", ""),
            ("Build", "tvpsc"),
            ("ProjectName", project_name),
            ("DPI", &dpi),
            ("Camera.FrameRate", &fps),
            ("Camera.Height", &height),
            ("Camera.PixelAspectRatio", "1.000000"),
            ("Camera.Width", &width),
            ("Drawings", "1"),
            ("FrameRate", &fps),
            ("Height", &height),
            ("Host", "TVP Animation 11"),
            ("OS", "MACOSX64"),
            ("PixelAspectRatio", "1.000000"),
            ("Shots", "1"),
            ("StartFrame", "1"),
            ("Camera.FieldOrder", "0"),
            ("FieldOrder", "0"),
            ("Locked", "0"),
            ("SaveHistory", "0"),
            ("UniqueID", &auid()),
            ("Width", &width),
        ]),
    );
    let sound = section(
        SOUND_GUID,
        b"\xef\xbb\xbf[sound]\nannotation.count=0\ndisclosed=0\nmute=0\ntrackcount=0\nvolume=1\n\n"
            .to_vec(),
    );
    let config = section(
        CONFIG_GUID,
        format!("\u{feff}[guigroup]\n{groups}\n[restoresession]\nactiveclip=0\n\n").into_bytes(),
    );
    let panel = section(PANEL_GUID, vec![0; 1024]);
    Ok(section(
        ROOT_GUID,
        [
            project,
            preview,
            sound,
            config,
            panel,
            empty_library(),
            scene,
        ]
        .concat(),
    ))
}

fn validate_dimensions(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("TVPP dimensions must be non-zero".into());
    }
    let n = u64::from(w)
        .checked_mul(u64::from(h))
        .ok_or_else(|| "TVPP pixel count overflow".to_string())?;
    if n > MAX_PIXELS {
        return Err("TVPP image exceeds safety pixel limit".into());
    }
    if w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
        return Err("TVPP dimensions exceed 16-bit format fields".into());
    }
    Ok(())
}

fn encode_layer(layer: &crate::Layer, w: u32, h: u32, group: u16) -> Result<Vec<u8>, String> {
    if layer.exposures.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let first = layer.start;
    let last = first + layer.exposures.len() as u32 - 1;
    let mut lrhd = [0u8; 104];
    lrhd[..4].copy_from_slice(&1u32.to_be_bytes());
    lrhd[4..8].copy_from_slice(&first.to_be_bytes());
    lrhd[8..12].copy_from_slice(&last.to_be_bytes());
    lrhd[12..16].copy_from_slice(&(layer.exposures.len() as u32).to_be_bytes());
    lrhd[19] = layer.opacity;
    let mut flags = 0u32;
    if !layer.visible {
        flags |= 1;
    }
    if layer.meta.locked {
        flags |= 1 << 4;
    }
    lrhd[28..32].copy_from_slice(&flags.to_be_bytes());
    lrhd[44..46].copy_from_slice(&layer.meta.post.to_be_bytes());
    lrhd[52..54].copy_from_slice(&layer.meta.pre.to_be_bytes());
    lrhd[54..56].copy_from_slice(&1u16.to_be_bytes());
    lrhd[56..58].copy_from_slice(&group.to_be_bytes());
    lrhd[60..64].copy_from_slice(&layer.blend.to_be_bytes());
    let mut layer_name = layer.name.as_bytes().to_vec();
    layer_name.push(0);
    // LNAM/LNAW include the alignment byte in their declared lengths.
    if layer_name.len() % 2 != 0 {
        layer_name.push(0);
    }
    out.extend_from_slice(&chunk(b"LNAM", &layer_name));
    out.extend_from_slice(&chunk(b"LNAW", &layer_name));
    out.extend_from_slice(&chunk(b"LRHD", &lrhd));
    let mut first_use = vec![None; layer.cels.len()];
    for (local, exp) in layer.exposures.iter().copied().enumerate() {
        if local == 0 && !matches!(exp, Exposure::Cel(_)) {
            let blank = Raster {
                width: w,
                height: h,
                rgba: vec![0; (w * h * 4) as usize],
            };
            let packed = packbits_region(&blank, 0, 0, w, h)?;
            out.extend_from_slice(&chunk(b"ZCHK", &zchk(b"DBOD", &packed)?));
            continue;
        }
        match exp {
            Exposure::Blank => {
                let mut raw = Vec::with_capacity(20);
                raw.extend_from_slice(&5u32.to_be_bytes());
                raw.extend_from_slice(&[0u8; 16]);
                out.extend_from_slice(&chunk(b"ZCHK", &zchk(b"SRAW", &raw)?));
            }
            Exposure::Hold => {
                let raw = [0u8; 12];
                let mut raw = raw;
                raw[..4].copy_from_slice(&6u32.to_be_bytes());
                raw[4..8].copy_from_slice(&1u32.to_be_bytes());
                out.extend_from_slice(&chunk(b"ZCHK", &zchk(b"SRAW", &raw)?));
            }
            Exposure::Cel(index) => {
                let slot = first_use.get_mut(index).ok_or("Invalid drawing index")?;
                if let Some(frame) = *slot {
                    let mut raw = Vec::new();
                    raw.extend_from_slice(&2u32.to_be_bytes());
                    raw.extend_from_slice(&u32::to_be_bytes(frame));
                    raw.extend_from_slice(&0u32.to_be_bytes());
                    out.extend_from_slice(&chunk(b"ZCHK", &zchk(b"SRAW", &raw)?));
                } else {
                    let raster = layer
                        .cels
                        .get(index)
                        .ok_or_else(|| format!("layer cel index {index} out of range"))?
                        .raster(w, h)?;
                    *slot = Some(local as u32);
                    if local == 0 {
                        let packed = packbits_region(&raster, 0, 0, w, h)?;
                        out.extend_from_slice(&chunk(b"ZCHK", &zchk(b"DBOD", &packed)?));
                    } else {
                        let raw = tiles(raster)?;
                        out.extend_from_slice(&chunk(b"ZCHK", &zchk(b"SRAW", &raw)?));
                    }
                }
            }
        }
    }
    // The ID and user-data lists are indexed by frame, not distinct cel.
    let mut lext = String::from("[images auid]\n");
    let record = section(FRAME_DATA, vec![0; 4]);
    let mut records = Vec::with_capacity(record.len() * layer.exposures.len());
    for index in 0..layer.exposures.len() {
        lext.push_str(&format!("{index}={}\n", auid()));
        records.extend_from_slice(&record);
    }
    lext.push_str("\n[images name]\n");
    for (local, exposure) in layer.exposures.iter().copied().enumerate() {
        if let Exposure::Cel(index) = exposure {
            if let Some(cel) = layer.cels.get(index) {
                if !cel.name.is_empty() {
                    lext.push_str(&format!(
                        "{}={}\n",
                        local,
                        cel.name.replace(['\r', '\n', '\0'], " ")
                    ));
                }
            }
        }
    }
    lext.push_str("\n");
    let mut lext_bytes = vec![0xef, 0xbb, 0xbf];
    lext_bytes.extend_from_slice(lext.as_bytes());
    out.extend_from_slice(&chunk(b"LEXT", &lext_bytes));
    out.extend_from_slice(&chunk(b"UDAT", &section(USER_DATA, records)));
    Ok(out)
}

fn group_settings(palette: &[(String, Option<[u8; 3]>)]) -> String {
    let mut settings = String::from("color00=72 72 72 255\n");
    for (i, (name, color)) in palette.iter().enumerate() {
        let [r, g, b] = color.unwrap_or([72, 72, 72]);
        let index = i + 1;
        settings.push_str(&format!(
            "color{index:02}={r} {g} {b} 255\nname{index:02}={}\n",
            name.replace(['\r', '\n', '\0'], " ")
        ));
    }
    // Group display and visibility are independent of LRHD visibility.
    for index in 0..=32 {
        settings.push_str(&format!(
            "layergroupdisplayed{index:02}=1\nvisibility{index:02}=1\n"
        ));
    }
    settings
}

fn clip_iff(
    doc: &Document,
    layers: &[u8],
    thumb: &[u8],
    groups: &str,
    view: &OpeningView,
) -> Result<Vec<u8>, String> {
    let mut c = Vec::new();
    c.extend_from_slice(&chunk(b"XS24", thumb));
    let mut dgb = Vec::new();
    dgb.extend_from_slice(&(doc.width as u16).to_be_bytes());
    dgb.extend_from_slice(&(doc.height as u16).to_be_bytes());
    dgb.extend_from_slice(&1u16.to_be_bytes());
    dgb.extend_from_slice(&0x8080u16.to_be_bytes());
    c.extend_from_slice(&chunk(b"DGBL", &dgb));
    let mut dpel = Vec::new();
    dpel.extend_from_slice(&4u32.to_be_bytes());
    for (id, bits) in [(0x11u16, 8u16), (1, 8), (2, 8), (3, 8)] {
        dpel.extend_from_slice(&id.to_be_bytes());
        dpel.extend_from_slice(&bits.to_be_bytes());
    }
    c.extend_from_slice(&chunk(b"DPEL", &dpel));
    let mut dloc = Vec::new();
    dloc.extend_from_slice(&(doc.width as u16).to_be_bytes());
    dloc.extend_from_slice(&(doc.height as u16).to_be_bytes());
    dloc.extend_from_slice(&0u16.to_be_bytes());
    dloc.extend_from_slice(&0u16.to_be_bytes());
    c.extend_from_slice(&chunk(b"DLOC", &dloc));
    c.extend_from_slice(&chunk(b"BGMD", &8u32.to_be_bytes()));
    c.extend_from_slice(&chunk(b"ARAT", &[0, 0x0f, 0x42, 0x40, 0, 0x0f, 0x42, 0x40]));
    c.extend_from_slice(&chunk(b"CRLR", &view.layer.to_be_bytes()));
    c.extend_from_slice(&chunk(b"BGP1", &[255, 255, 255, 255]));
    c.extend_from_slice(&chunk(b"BGP2", &[240, 240, 240, 255]));
    c.extend_from_slice(&chunk(b"ANNO", b"TV[P]SC\0\0"));
    let rate = (doc.fps * 1000.0).round() as u32;
    c.extend_from_slice(&chunk(b"FRAT", &rate.to_be_bytes()));
    c.extend_from_slice(&chunk(b"FILD", &[0, 0, 0, 5, 0, 0, 0, 1]));
    c.extend_from_slice(&chunk(b"MARK", &[]));
    let mut marks = Vec::new();
    for (frame, name) in &doc.meta.markers {
        if *frame >= doc.frames || matches!(name.as_str(), "MarkIn" | "MarkOut") {
            continue;
        }
        let (layer, color) = crate::animation::image_mark(name).unwrap_or((0, 1));
        if layer < doc.layers.len() {
            marks.extend_from_slice(&(layer as u32).to_be_bytes());
            marks.extend_from_slice(&frame.to_be_bytes());
            marks.extend_from_slice(&color.to_be_bytes());
        }
    }
    if !marks.is_empty() {
        c.extend_from_slice(&chunk(b"IMRK", &marks));
    }
    c.extend_from_slice(&chunk(b"XSHT", &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x13, 0x88]));
    let mut notes = [0; 80];
    notes[..12].copy_from_slice(&[0, 0, 2, 0, 0, 0, 0, 200, 0, 0, 0, 40]);
    c.extend_from_slice(&chunk(b"TLNT", &notes));
    c.extend_from_slice(layers);
    c.extend_from_slice(&chunk(b"STCK", b"\xef\xbb\xbf[stack]\ncount=0\n\n"));
    c.extend_from_slice(&chunk(
        b"XSRC",
        b"\xef\xbb\xbf[xsheet sources]\ncount=0\n\n",
    ));
    let mut fcfg = String::from("[audio]\ntrackcount=0\nvolume=1\n\n[cameradata]\nmeditedpoint=-1\nmmode=2\nmmotionblur=0\nmprofile_prof_linear=1\nmprofile_prof_numpoint=2\nmprofile_prof_point0=0 0\nmprofile_prof_point1=1 1\n");
    fcfg.push_str(&format!("pathcount={}\n", doc.meta.camera.len()));
    for (i, key) in doc.meta.camera.iter().enumerate() {
        fcfg.push_str(&format!("mpoints-{i}-x={}\nmpoints-{i}-y={}\nmpoints-{i}-rotation={}\nmpoints-{i}-zoomfactor={}\n", key.x, key.y, key.rotation, key.zoom));
    }
    fcfg.push_str(&format!(
        "\n[guiobjectcolors]\n{groups}\n[info]\nuserposition={}\n\n[xsheet]\nshowxsheetonly=0\n\n",
        view.frame
    ));
    let mut fcfg_bytes = vec![0xef, 0xbb, 0xbf];
    fcfg_bytes.extend_from_slice(fcfg.as_bytes());
    c.extend_from_slice(&chunk(b"FCFG", &fcfg_bytes));
    let mut body = Vec::with_capacity(4 + c.len());
    body.extend_from_slice(b"TVPP");
    body.extend_from_slice(&c);
    let mut form = Vec::with_capacity(8 + body.len());
    form.extend_from_slice(b"FORM");
    form.extend_from_slice(&(body.len() as u32).to_be_bytes());
    form.extend_from_slice(&body);
    Ok(form)
}

fn chunk(tag: &[u8; 4], p: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(8 + p.len() + 1);
    o.extend_from_slice(tag);
    o.extend_from_slice(&(p.len() as u32).to_be_bytes());
    o.extend_from_slice(p);
    if p.len() % 2 != 0 {
        o.push(0)
    }
    o
}
fn section(g: [u8; 16], p: Vec<u8>) -> Vec<u8> {
    let mut o = Vec::with_capacity(24 + p.len());
    o.extend_from_slice(&g);
    o.extend_from_slice(&(p.len() as u64).to_be_bytes());
    o.extend_from_slice(&p);
    o
}
fn kv(es: &[(&str, &str)]) -> Vec<u8> {
    let mut o = Vec::new();
    o.extend_from_slice(&(es.len() as u32).to_be_bytes());
    let mut pairs = es.to_vec();
    pairs.sort_unstable_by_key(|(key, _)| *key);
    for (k, v) in pairs {
        utf16(&mut o, k);
        utf16(&mut o, v)
    }
    o
}
fn utf16(o: &mut Vec<u8>, s: &str) {
    let u: Vec<u16> = s.encode_utf16().collect();
    o.extend_from_slice(&(u.len() as u16).to_be_bytes());
    for x in u {
        o.extend_from_slice(&x.to_be_bytes())
    }
}

struct OpeningView {
    frame: u32,
    layer: u32,
    width: u32,
    height: u32,
}

fn fit(width: u32, height: u32, limit: u32) -> (u32, u32) {
    let longest = width.max(height);
    let scale = |v: u32| ((v * limit + longest / 2) / longest).max(1);
    (scale(width), scale(height))
}

fn opening_view(doc: &Document) -> Result<OpeningView, String> {
    let mut first = None;
    let mut active = None;
    for (index, layer) in doc.layers.iter().enumerate() {
        if !layer.visible || layer.opacity == 0 {
            continue;
        }
        let mut ink = false;
        for (frame, exp) in layer.timeline(doc.frames)?.into_iter().enumerate() {
            match exp {
                Exposure::Hold => (),
                Exposure::Blank => ink = false,
                Exposure::Cel(id) => {
                    ink = layer.cels.get(id).ok_or("Invalid drawing index")?.width > 0
                }
            }
            if ink {
                let position = (frame as u32, index as u32);
                if first.is_none_or(|prev| position < prev) {
                    first = Some(position);
                }
                if frame as u32 == doc.current {
                    active = Some(position);
                    break;
                }
            }
        }
        if active.is_some() {
            break;
        }
    }
    let (frame, layer) = active
        .or(first)
        .ok_or("时间轴没有可见的非透明画面，已停止导出。请检查图层显隐、曝光和画布范围。")?;
    let (width, height) = fit(doc.width, doc.height, 128);
    Ok(OpeningView {
        frame,
        layer,
        width,
        height,
    })
}

// Approximate source-over for the preview only. The editable track payloads
// retain their original visibility, opacity, blend mode and exposure records.
fn thumbnail(doc: &Document, view: &OpeningView) -> Result<Vec<u8>, String> {
    let mut canvas =
        csp_format::RgbaImage::try_new(doc.width, doc.height).map_err(|e| e.to_string())?;
    for layer in doc
        .layers
        .iter()
        .rev()
        .filter(|l| l.visible && l.opacity > 0)
    {
        let track = layer.timeline(view.frame + 1)?;
        let Some(Exposure::Cel(id)) = track.iter().rev().find(|&&e| e != Exposure::Hold) else {
            continue;
        };
        let cel = &layer.cels[*id];
        if cel.width == 0 {
            continue;
        }
        let mut pixels = cel.pixels()?;
        if layer.opacity != 255 {
            for alpha in pixels.iter_mut().skip(3).step_by(4) {
                *alpha = ((u16::from(*alpha) * u16::from(layer.opacity) + 127) / 255) as u8;
            }
        }
        canvas.draw_over(
            &csp_format::RgbaImage {
                width: cel.width,
                height: cel.height,
                pixels,
            },
            cel.x,
            cel.y,
        );
    }
    if !canvas.pixels.iter().skip(3).step_by(4).any(|&a| a > 0) {
        return Err("打开帧没有画布内的可见像素，已停止导出".into());
    }
    let mut rgb = Vec::with_capacity(6 + (view.width * view.height * 3) as usize);
    rgb.extend_from_slice(&(view.width as u16).to_be_bytes());
    rgb.extend_from_slice(&(view.height as u16).to_be_bytes());
    rgb.extend_from_slice(&[0, 0]);
    for pixel in canvas
        .resize_area(view.width, view.height)
        .pixels
        .chunks_exact(4)
    {
        let alpha = u16::from(pixel[3]);
        rgb.extend(
            pixel[..3]
                .iter()
                .map(|&v| 255 - (((255 - u16::from(v)) * alpha + 127) / 255) as u8),
        );
    }
    Ok(rgb)
}

fn tiles(r: Raster) -> Result<Vec<u8>, String> {
    let mut o = Vec::new();
    // The SRAW type is itself the tile size, not a separate field.
    o.extend_from_slice(&64u32.to_be_bytes());
    let source = csp_format::RgbaImage {
        width: r.width,
        height: r.height,
        pixels: r.rgba,
    };
    let thumb = sraw_thumbnail(&source)?;
    o.extend_from_slice(&(thumb.len() as u32).to_be_bytes());
    o.extend_from_slice(&thumb);
    let r = Raster {
        width: source.width,
        height: source.height,
        rgba: source.pixels,
    };
    let nx = r.width.div_ceil(64);
    let ny = r.height.div_ceil(64);
    let mut empty_tile = None;
    o.extend_from_slice(&(nx * ny).to_be_bytes());
    for ty in 0..ny {
        for tx in 0..nx {
            let tw = (r.width - tx * 64).min(64);
            let th = (r.height - ty * 64).min(64);
            let empty = (0..th).all(|y| {
                let start = (((ty * 64 + y) * r.width + tx * 64) * 4) as usize;
                r.rgba[start..start + (tw * 4) as usize]
                    .chunks_exact(4)
                    .all(|p| p[3] == 0)
            });
            if empty {
                if let Some(index) = empty_tile {
                    o.extend_from_slice(&[0; 8]);
                    o.extend_from_slice(&u32::to_be_bytes(index));
                    continue;
                }
                if tw == 64 && th == 64 {
                    empty_tile = Some(ty * nx + tx);
                }
            }
            let raw = packbits_region(&r, tx * 64, ty * 64, tw, th)?;
            o.extend_from_slice(&(raw.len() as u32).to_be_bytes());
            o.extend_from_slice(&raw);
        }
    }
    Ok(o)
}

fn sraw_thumbnail(r: &csp_format::RgbaImage) -> Result<Vec<u8>, String> {
    let (w, h) = fit(r.width, r.height, 96);
    let small = r.resize_area(w, h);
    let packed = packbits_region(
        &Raster {
            width: w,
            height: h,
            rgba: small.pixels,
        },
        0,
        0,
        w,
        h,
    )?;
    let mut out = Vec::with_capacity(8 + packed.len());
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&packed);
    Ok(out)
}

fn packbits_region(r: &Raster, x0: u32, y0: u32, w: u32, h: u32) -> Result<Vec<u8>, String> {
    let mut raw = Vec::new();
    for y in 0..h {
        let mut row = Vec::with_capacity((w * 4) as usize);
        for x in 0..w {
            let i = (((y0 + y) * r.width + x0 + x) * 4) as usize;
            let rr = r.rgba[i];
            let gg = r.rgba[i + 1];
            let bb = r.rgba[i + 2];
            let aa = r.rgba[i + 3];
            let pm = |c: u8| ((u16::from(c) * u16::from(aa) + 127) / 255) as u8;
            row.extend_from_slice(&[aa, pm(rr), pm(gg), pm(bb)]);
        }
        let mut p = 0usize;
        while p < w as usize {
            let mut run = 1usize;
            while p + run < w as usize
                && run < 128
                && row[p * 4..p * 4 + 4] == row[(p + run) * 4..(p + run) * 4 + 4]
            {
                run += 1
            }
            if run >= 2 {
                raw.push((257 - run) as u8);
                raw.extend_from_slice(&row[p * 4..p * 4 + 4]);
                p += run
            } else {
                let s = p;
                p += 1;
                while p < w as usize && p - s < 128 {
                    if p + 1 < w as usize
                        && row[p * 4..p * 4 + 4] == row[(p + 1) * 4..(p + 1) * 4 + 4]
                    {
                        break;
                    }
                    p += 1
                }
                raw.push((p - s - 1) as u8);
                raw.extend_from_slice(&row[s * 4..p * 4]);
            }
        }
    }
    Ok(raw)
}
fn zchk(tag: &[u8; 4], raw: &[u8]) -> Result<Vec<u8>, String> {
    // The inner DBOD/SRAW length *includes* its alignment byte, independent
    // of the outer ZCHK alignment. PackBits uses the 0x80 terminator.
    let length = raw.len().next_multiple_of(2);
    let mut inner = Vec::with_capacity(8 + length);
    inner.extend_from_slice(tag);
    inner.extend_from_slice(&(length as u32).to_be_bytes());
    inner.extend_from_slice(raw);
    inner.resize(8 + length, if tag == b"DBOD" { 0x80 } else { 0 });
    let mut blocks = Vec::new();
    for p in inner.chunks(65536) {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(p).map_err(|e| e.to_string())?;
        let q = z.finish().map_err(|e| e.to_string())?;
        blocks.extend_from_slice(&100u32.to_be_bytes());
        blocks.extend_from_slice(&(p.len() as u32).to_be_bytes());
        blocks.extend_from_slice(&(q.len() as u32).to_be_bytes());
        blocks.extend_from_slice(&q)
    }
    let n = inner.len().div_ceil(65536);
    let mut o = Vec::with_capacity(20 + blocks.len());
    o.extend_from_slice(&inner[..8]);
    o.extend_from_slice(b"czmp");
    o.extend_from_slice(&((12 + blocks.len()) as u32).to_be_bytes());
    o.extend_from_slice(&(n as u32).to_be_bytes());
    o.extend_from_slice(&blocks);
    if o.len() % 2 != 0 {
        o.push(0);
    }
    Ok(o)
}
