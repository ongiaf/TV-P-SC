//! Layered project conversion. PTXFER archives from older releases are read-only.

mod animation;
mod preflight;
pub use preflight::{preflight, Preflight};
mod fidelity;
use animation::{CameraKey, Cel, Document, Exposure, Layer, LayerMeta, ProjectMeta};
mod clip;
mod clip_read;
mod clip_timeline;
mod tvpp_read;
mod tvpp_write;

struct Raster {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub mod gui;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub use gui::App;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[nsh_core::prelude::native_module("tvpsc/native")]
fn native(registry: &mut nsh_core::prelude::Registry) {
    registry.register::<App>();
}

const MAGIC: &[u8; 8] = b"PTXFER\0\x01";
const VERSION: u16 = 1;
const HEADER_LEN: usize = 8 + 2 + 1 + 1 + 8 + 4 + 8;
const MAX_METADATA: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Tvp,
    Csp,
    Unknown,
}

impl FileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tvp => "tvp",
            Self::Csp => "csp",
            Self::Unknown => "unknown",
        }
    }

    #[cfg(test)]
    fn code(self) -> u8 {
        match self {
            Self::Tvp => 1,
            Self::Csp => 2,
            Self::Unknown => 0,
        }
    }

    fn from_code(value: u8) -> Result<Self, TransferError> {
        match value {
            0 => Ok(Self::Unknown),
            1 => Ok(Self::Tvp),
            2 => Ok(Self::Csp),
            _ => Err(TransferError::MalformedContainer(format!(
                "unknown file-kind code {value}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    TvpToCsp,
    CspToTvp,
}

/// Compatibility mode keeps the exposure tracks but stores the camera and
/// labels only in the accompanying report, never flattening the drawings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClipMode {
    #[default]
    Full,
    Compatible,
}

impl Direction {
    pub fn source(self) -> FileKind {
        match self {
            Self::TvpToCsp => FileKind::Tvp,
            Self::CspToTvp => FileKind::Csp,
        }
    }

    pub fn target(self) -> FileKind {
        match self {
            Self::TvpToCsp => FileKind::Csp,
            Self::CspToTvp => FileKind::Tvp,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatibilityInfo {
    pub source: FileKind,
    pub target: FileKind,
    pub original_size: u64,
    pub payload_checksum: u64,
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectInfo {
    pub kind: FileKind,
    pub size: u64,
    pub magic_hex: String,
    pub compatibility: Option<CompatibilityInfo>,
}

#[derive(Debug)]
pub enum TransferError {
    Io(std::io::Error),
    InvalidInput(String),
    MalformedContainer(String),
    DirectionMismatch {
        expected: Direction,
        source: FileKind,
        target: FileKind,
    },
}

impl fmt::Display for TransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::MalformedContainer(msg) => write!(f, "malformed compatibility container: {msg}"),
            Self::DirectionMismatch {
                expected,
                source,
                target,
            } => write!(
                f,
                "container direction mismatch: expected {} -> {}, got {} -> {}",
                expected.source().as_str(),
                expected.target().as_str(),
                source.as_str(),
                target.as_str()
            ),
        }
    }
}

impl std::error::Error for TransferError {}

impl From<std::io::Error> for TransferError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Convert a native project, or recover the original project from a legacy archive.
pub fn convert_bytes(input: &[u8], direction: Direction) -> Result<Vec<u8>, TransferError> {
    Ok(convert_part(input, direction, 0, ClipMode::Full, &|_| {})?.0)
}

/// Percentages are weighted milestones, not an estimate of elapsed time.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Update {
    stage: &'static str,
    percent: u8,
    layers: Option<(usize, usize)>,
}

fn convert_part(
    input: &[u8],
    direction: Direction,
    index: usize,
    mode: ClipMode,
    notify: &dyn Fn(Update),
) -> Result<(Vec<u8>, Option<Document>), TransferError> {
    if let Some(container) = parse_container(input)? {
        if container.target != direction.source() || container.source != direction.target() {
            return Err(TransferError::DirectionMismatch {
                expected: direction,
                source: container.target,
                target: container.source,
            });
        }
        if detect_kind(&container.payload) != container.source {
            return Err(TransferError::MalformedContainer(
                "unexpected original file type".into(),
            ));
        }
        return Ok((container.payload, None));
    }
    if detect_kind(input) != direction.source() {
        return Err(TransferError::InvalidInput(format!(
            "expected a native {} project",
            direction.source().as_str()
        )));
    }
    let phase = |stage, base: u8, span: u8| {
        move |done: usize, total: usize| {
            notify(Update {
                stage,
                percent: base + (done.min(total) * span as usize / total.max(1)) as u8,
                layers: None,
            });
        }
    };
    let reading = phase("读取图层与时间轴", 4, 30);
    reading(0, 1);
    let doc = match direction {
        Direction::TvpToCsp => tvpp_read::decode_at(input, index, &reading),
        // Preserve CSP camera curves as TVPaint camera keys. Baking here would
        // apply the transform to pixels and then write the same camera again.
        Direction::CspToTvp => clip_read::read(input, index, false, &reading),
    }
    .map_err(TransferError::InvalidInput)?;
    let writing = |count: usize| {
        let total = doc.layers.len();
        notify(Update {
            stage: "写入图层与动画纸",
            percent: 35 + (count * 33 / total.max(1)) as u8,
            layers: Some((count, total)),
        });
    };
    writing(0);
    let bytes = match direction {
        Direction::TvpToCsp => clip::encode(&doc, mode, &writing),
        Direction::CspToTvp => tvpp_write::encode(&doc, &writing),
    }
    .map_err(TransferError::InvalidInput)?;
    let checking = phase("回读目标工程", 69, 23);
    checking(0, 1);
    let decoded = match direction {
        Direction::TvpToCsp => clip_read::read(&bytes, 0, false, &checking),
        Direction::CspToTvp => tvpp_read::decode_at(&bytes, 0, &checking),
    }
    .map_err(TransferError::InvalidInput)?;
    notify(Update {
        stage: "逐帧核对曝光和像素",
        percent: 93,
        layers: None,
    });
    doc.verify(&decoded).map_err(TransferError::InvalidInput)?;
    Ok((bytes, Some(doc)))
}

impl Direction {
    fn extension(self) -> &'static str {
        match self {
            Self::TvpToCsp => "clip",
            Self::CspToTvp => "tvpp",
        }
    }
}

pub fn convert_file<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output: Q,
    direction: Direction,
) -> Result<(), TransferError> {
    let bytes = fs::read(input)?;
    if preflight(&bytes)
        .map_err(TransferError::InvalidInput)?
        .parts
        .len()
        > 1
    {
        return Err(TransferError::InvalidInput(
            "Choose a clip or timeline with --part or --all".into(),
        ));
    }
    save_part(&bytes, output.as_ref(), direction, 0).map(|_| ())
}

pub fn save_part(
    bytes: &[u8],
    output: &Path,
    direction: Direction,
    index: usize,
) -> Result<String, TransferError> {
    save_part_with_mode(bytes, output, direction, index, ClipMode::Full)
}

pub fn save_part_with_mode(
    bytes: &[u8],
    output: &Path,
    direction: Direction,
    index: usize,
    mode: ClipMode,
) -> Result<String, TransferError> {
    save_with_progress(bytes, output, direction, index, mode, &|_| {}).map(|saved| saved.0)
}

fn save_with_progress(
    bytes: &[u8],
    output: &Path,
    direction: Direction,
    index: usize,
    mode: ClipMode,
    notify: &dyn Fn(Update),
) -> Result<(String, Option<serde_json::Value>), TransferError> {
    if !output
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(direction.extension()))
    {
        return Err(TransferError::InvalidInput(format!(
            "expected .{} output",
            direction.extension()
        )));
    }
    let restore = bytes.starts_with(MAGIC);
    if mode == ClipMode::Compatible && (restore || direction != Direction::TvpToCsp) {
        return Err(TransferError::InvalidInput(
            "兼容模式仅适用于 TVPP 转 CLIP".into(),
        ));
    }
    fidelity::check_destination(output, !restore)?;
    let (converted, doc) = convert_part(bytes, direction, index, mode, notify)?;
    notify(Update {
        stage: "保存文件",
        percent: 98,
        layers: None,
    });
    let saved = fidelity::save(output, &converted, doc.as_ref(), mode)?;
    notify(Update {
        stage: "已保存",
        percent: 100,
        layers: None,
    });
    Ok(saved)
}

pub fn inspect_bytes(input: &[u8]) -> Result<InspectInfo, TransferError> {
    let magic_hex = input.iter().take(16).map(|b| format!("{b:02x}")).collect();
    if let Some(container) = parse_container(input)? {
        return Ok(InspectInfo {
            kind: container.target,
            size: input.len() as u64,
            magic_hex,
            compatibility: Some(CompatibilityInfo {
                source: container.source,
                target: container.target,
                original_size: container.original_size,
                payload_checksum: container.payload_checksum,
                metadata: container.metadata,
            }),
        });
    }
    Ok(InspectInfo {
        kind: detect_kind(input),
        size: input.len() as u64,
        magic_hex,
        compatibility: None,
    })
}

pub fn inspect_file<P: AsRef<Path>>(path: P) -> Result<InspectInfo, TransferError> {
    inspect_bytes(&fs::read(path)?)
}

/// Returns a short human-readable inspection report suitable for CLI or GUI.
pub fn format_inspect(info: &InspectInfo) -> String {
    let mut out = format!(
        "kind={}\nsize={} bytes\nmagic={}\n",
        info.kind.as_str(),
        info.size,
        info.magic_hex
    );
    if let Some(c) = &info.compatibility {
        out.push_str(&format!(
            "container=compatibility\nsource={}\ntarget={}\noriginal_size={} bytes\nchecksum={:016x}\n",
            c.source.as_str(), c.target.as_str(), c.original_size, c.payload_checksum
        ));
        for (key, value) in &c.metadata {
            out.push_str(&format!("meta.{key}={value}\n"));
        }
    } else {
        out.push_str(if info.kind == FileKind::Unknown {
            "container=unknown\n"
        } else {
            "container=native\n"
        });
    }
    out
}

fn detect_kind(input: &[u8]) -> FileKind {
    // These are intentionally conservative signatures. A sample that does not
    // match is reported as unknown rather than guessed from an arbitrary offset.
    // TVPP stores its root GUID before the textual IFF payload; this is the
    // observed TVPaint 11 signature, unlike the older textual TVP marker.
    const TVPP_11_ROOT: &[u8; 16] = &[
        0x33, 0x84, 0x78, 0x0e, 0xbc, 0x40, 0x11, 0xd7, 0x85, 0xaf, 0x00, 0x10, 0x5a, 0xaf, 0xaa,
        0xab,
    ];
    if input.starts_with(b"CSFCHUNK") {
        FileKind::Csp
    } else if input.starts_with(TVPP_11_ROOT) {
        FileKind::Tvp
    } else {
        FileKind::Unknown
    }
}

struct ParsedContainer {
    source: FileKind,
    target: FileKind,
    original_size: u64,
    payload_checksum: u64,
    metadata: BTreeMap<String, String>,
    payload: Vec<u8>,
}

#[cfg(test)]
fn build_container(payload: &[u8], direction: Direction) -> Vec<u8> {
    let metadata = format!(
        "source={}\ntarget={}\noriginal_magic={}\n",
        direction.source().as_str(),
        direction.target().as_str(),
        payload
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let checksum = fnv1a(payload);
    let mut out = Vec::with_capacity(HEADER_LEN + metadata.len() + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.push(direction.source().code());
    out.push(direction.target().code());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(metadata.as_bytes());
    out.extend_from_slice(payload);
    out
}

fn parse_container(input: &[u8]) -> Result<Option<ParsedContainer>, TransferError> {
    if !input.starts_with(MAGIC) {
        return Ok(None);
    }
    if input.len() < HEADER_LEN {
        return Err(TransferError::MalformedContainer("truncated header".into()));
    }
    let version = u16::from_le_bytes([input[8], input[9]]);
    if version != VERSION {
        return Err(TransferError::MalformedContainer(format!(
            "unsupported version {version}"
        )));
    }
    let source = FileKind::from_code(input[10])?;
    let target = FileKind::from_code(input[11])?;
    let payload_len = u64::from_le_bytes(input[12..20].try_into().unwrap());
    let metadata_len = u32::from_le_bytes(input[20..24].try_into().unwrap()) as usize;
    let checksum = u64::from_le_bytes(input[24..32].try_into().unwrap());
    if metadata_len > MAX_METADATA {
        return Err(TransferError::MalformedContainer(
            "metadata too large".into(),
        ));
    }
    let payload_len_usize = usize::try_from(payload_len).map_err(|_| {
        TransferError::MalformedContainer("payload length overflows platform".into())
    })?;
    let total = HEADER_LEN
        .checked_add(metadata_len)
        .and_then(|v| v.checked_add(payload_len_usize))
        .ok_or_else(|| TransferError::MalformedContainer("length overflow".into()))?;
    if total != input.len() {
        return Err(TransferError::MalformedContainer(format!(
            "length mismatch: header declares {total} bytes, got {}",
            input.len()
        )));
    }
    let metadata_bytes = &input[HEADER_LEN..HEADER_LEN + metadata_len];
    let metadata_text = std::str::from_utf8(metadata_bytes)
        .map_err(|_| TransferError::MalformedContainer("metadata is not UTF-8".into()))?;
    let mut metadata = BTreeMap::new();
    for line in metadata_text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            metadata.insert(key.to_owned(), value.to_owned());
        }
    }
    let payload = input[HEADER_LEN + metadata_len..].to_vec();
    if fnv1a(&payload) != checksum {
        return Err(TransferError::MalformedContainer(
            "payload checksum mismatch".into(),
        ));
    }
    Ok(Some(ParsedContainer {
        source,
        target,
        original_size: payload_len,
        payload_checksum: checksum,
        metadata,
        payload,
    }))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_conversion_preserves_opaque_pixels_across_tile_boundaries() {
        let image = Raster {
            width: 259,
            height: 135,
            rgba: (0..259 * 135)
                .flat_map(|n| [n as u8, (n / 259) as u8, 40, 255])
                .collect(),
        };
        let mut doc = Document {
            meta: ProjectMeta {
                dpi: 144.,
                name: "镜头 A".into(),
                ..Default::default()
            },
            width: image.width,
            height: image.height,
            fps: 12.,
            current: 0,
            frames: 6,
            layers: vec![
                Layer {
                    meta: LayerMeta {
                        locked: true,
                        color: Some([20, 100, 200]),
                        ..Default::default()
                    },
                    name: "线稿".into(),
                    visible: false,
                    opacity: 180,
                    blend: 9,
                    start: 0,
                    exposures: vec![
                        Exposure::Cel(0),
                        Exposure::Hold,
                        Exposure::Blank,
                        Exposure::Cel(1),
                        Exposure::Cel(0),
                        Exposure::Hold,
                    ],
                    cels: vec![
                        Cel::new(
                            Raster {
                                width: image.width,
                                height: image.height,
                                rgba: image.rgba.clone(),
                            },
                            0,
                            0,
                        )
                        .unwrap(),
                        Cel::new(
                            Raster {
                                width: 1,
                                height: 1,
                                rgba: vec![23, 42, 88, 255],
                            },
                            258,
                            134,
                        )
                        .unwrap(),
                    ],
                },
                Layer {
                    meta: Default::default(),
                    name: "Background".into(),
                    visible: true,
                    opacity: 255,
                    blend: 0,
                    start: 0,
                    exposures: vec![Exposure::Cel(0); 6],
                    cels: vec![Cel::new(
                        Raster {
                            width: 1,
                            height: 1,
                            rgba: vec![0, 0, 255, 255],
                        },
                        0,
                        0,
                    )
                    .unwrap()],
                },
            ],
        };
        doc.layers[0].cels[0].name = "A-10".into();
        doc.layers[0].meta.group = vec!["人物".into()];
        let tvpp = tvpp_write::encode(&doc, &|_| {}).unwrap();
        let clip = convert_bytes(&tvpp, Direction::TvpToCsp).unwrap();
        let file = csp_format::ClipFile::from_bytes(clip.clone()).unwrap();
        for layer in file
            .layers
            .layers
            .iter()
            .filter(|l| l.kind == csp_format::LayerKind::Raster)
        {
            let base = file.mipmap_base(layer.render_mipmap).unwrap().unwrap();
            assert_eq!((base.parameter.width, base.parameter.height), (259, 135));
            assert_eq!(layer.pixel_origin(), (0, 0));
            assert!(base.data.is_some());
        }
        let checks = csp_format::verify::check_clip(clip.clone(), Default::default());
        assert!(checks.ok(), "{checks:?}");
        let updates = std::cell::RefCell::new(Vec::new());
        let (restored, _) = convert_part(&clip, Direction::CspToTvp, 0, ClipMode::Full, &|u| {
            updates.borrow_mut().push(u)
        })
        .unwrap();
        let updates = updates.into_inner();
        assert!(updates.windows(2).all(|u| u[0].percent <= u[1].percent));
        assert!(updates.iter().any(|u| u.layers == Some((1, 2))));
        assert!(updates.iter().all(|u| u.percent < 100));
        for loaded in [
            clip_read::read(&clip, 0, true, &|_, _| {}).unwrap(),
            tvpp_read::decode_at(&restored, 0, &|_, _| {}).unwrap(),
        ] {
            doc.verify(&loaded).unwrap();
            let first = &loaded.layers[0];
            assert_eq!(first.blend, 9);
            assert!(first.meta.locked);
            assert_eq!(first.meta.color, Some([20, 100, 200]));
            assert_eq!(first.cels[0].name, "A-10");
            assert_eq!(loaded.meta.dpi, 144.);
            assert!(first.cels[0].raster(259, 135).unwrap().rgba == image.rgba);
            assert_eq!(first.exposures[1], Exposure::Hold);
            assert_eq!(first.exposures[4], Exposure::Cel(0));
            let Exposure::Cel(id) = first.exposures[3] else {
                panic!("missing second drawing")
            };
            let second = first.cels[id].raster(259, 135).unwrap();
            assert_eq!(&second.rgba[second.rgba.len() - 4..], &[23, 42, 88, 255]);
        }
    }

    #[test]
    fn tvpp_opens_on_visible_drawing_and_previews_the_stack() {
        let layer = |name: &str, visible: bool, x: i64, color: [u8; 4]| Layer {
            name: name.into(),
            visible,
            meta: Default::default(),
            opacity: 255,
            blend: 0,
            start: 1,
            exposures: vec![Exposure::Cel(0), Exposure::Hold],
            cels: vec![Cel::new(
                Raster {
                    width: 1,
                    height: 1,
                    rgba: color.to_vec(),
                },
                x,
                0,
            )
            .unwrap()],
        };
        let mut doc = Document {
            width: 2,
            height: 1,
            fps: 24.,
            current: 0,
            frames: 3,
            meta: Default::default(),
            layers: vec![
                layer("off", false, 0, [0, 255, 0, 255]),
                layer("ab", true, 0, [255, 0, 0, 255]),
                layer("cd", true, 1, [0, 0, 255, 255]),
            ],
        };
        let bytes = tvpp_write::encode(&doc, &|_| {}).unwrap();
        let loaded = tvpp_read::decode_at(&bytes, 0, &|_, _| {}).unwrap();
        doc.verify(&loaded).unwrap();
        assert_eq!(loaded.current, 1);
        let xs = bytes.windows(8).position(|p| p == b"TVPPXS24").unwrap() + 18;
        assert_eq!(&bytes[xs..xs + 3], &[255, 0, 0]);
        assert_eq!(&bytes[xs + 127 * 3..xs + 128 * 3], &[0, 0, 255]);
        doc.current = 2;
        assert_eq!(
            tvpp_read::decode_at(&tvpp_write::encode(&doc, &|_| {}).unwrap(), 0, &|_, _| {})
                .unwrap()
                .current,
            2
        );
        doc.layers[1].visible = false;
        doc.layers[2].opacity = 0;
        assert!(tvpp_write::encode(&doc, &|_| {})
            .unwrap_err()
            .contains("没有可见"));
    }

    #[test]
    fn tvp_exposure_durations_survive_csp_timeline() {
        let cel = |rgba: [u8; 4], name: &str| {
            let mut cel = Cel::new(
                Raster {
                    width: 1,
                    height: 1,
                    rgba: rgba.to_vec(),
                },
                0,
                0,
            )
            .unwrap();
            cel.name = name.into();
            cel
        };
        let doc = Document {
            meta: Default::default(),
            width: 1,
            height: 1,
            fps: 24.,
            frames: 8,
            current: 0,
            layers: vec![Layer {
                meta: Default::default(),
                name: "Exposure".into(),
                visible: true,
                opacity: 255,
                blend: 0,
                start: 0,
                // Cel 0 is held through frame 4, blank at frame 5, and Cel 1 lasts through frame 7.
                exposures: vec![
                    Exposure::Cel(0),
                    Exposure::Hold,
                    Exposure::Hold,
                    Exposure::Hold,
                    Exposure::Hold,
                    Exposure::Blank,
                    Exposure::Cel(1),
                    Exposure::Hold,
                ],
                cels: vec![cel([255, 0, 0, 255], "red"), cel([0, 0, 255, 255], "blue")],
            }],
        };
        let clip = convert_bytes(
            &tvpp_write::encode(&doc, &|_| {}).unwrap(),
            Direction::TvpToCsp,
        )
        .unwrap();
        let decoded = clip_read::read(&clip, 0, false, &|_, _| {}).unwrap();
        let original = doc.layers[0].timeline(doc.frames).unwrap();
        let roundtrip = decoded.layers[0].timeline(decoded.frames).unwrap();
        assert_eq!(
            original, roundtrip,
            "CSP timeline changed TVPaint exposure durations"
        );
        assert_eq!(decoded.frames, 8);
        assert_eq!(decoded.fps, 24.);
    }

    #[test]
    fn camera_markers_and_layer_timing() {
        let mut cel = Cel::new(
            Raster {
                width: 1,
                height: 1,
                rgba: vec![255, 100, 0, 128],
            },
            3,
            2,
        )
        .unwrap();
        cel.name = "12a".into();
        let layer = Layer {
            meta: LayerMeta {
                pre: 1,
                post: 2,
                ..Default::default()
            },
            name: "A".into(),
            visible: true,
            opacity: 255,
            blend: 0,
            start: 1,
            exposures: vec![Exposure::Cel(0), Exposure::Blank, Exposure::Hold],
            cels: vec![cel],
        };
        use Exposure::{Blank, Cel as Drawing, Hold};
        assert_eq!(
            layer.timeline(6).unwrap(),
            [Blank, Drawing(0), Blank, Hold, Hold, Drawing(0)]
        );
        let mut doc = Document {
            width: 8,
            height: 8,
            fps: 24.,
            frames: 6,
            current: 1,
            layers: vec![layer],
            meta: ProjectMeta {
                name: "Turn".into(),
                markers: vec![(2, "hold".into())],
                onion: Some((1, 2)),
                camera: vec![
                    CameraKey {
                        frame: 0.,
                        x: 4.,
                        y: 4.,
                        zoom: 1.,
                        rotation: 0.,
                    },
                    CameraKey {
                        frame: 5.,
                        x: 5.,
                        y: 4.,
                        zoom: 1.,
                        rotation: 10.,
                    },
                ],
                ..Default::default()
            },
        };
        let bytes = clip::encode(&doc, ClipMode::Full, &|_| {}).unwrap();
        let file = csp_format::ClipFile::from_bytes(bytes.clone()).unwrap();
        let animation = file.animation().unwrap().unwrap();
        let timeline = animation.current_timeline().unwrap();
        for track in &timeline.tracks {
            assert!(!track.value_map.is_empty());
            for (slot, mixer) in track.mixers.iter().enumerate() {
                let (_, mixer) = mixer.as_ref().unwrap();
                let root = &mixer.root;
                assert_eq!(root.attribute("version"), Some("1.0.0"));
                assert!(root.find(&["Version-Information", "Version"]).is_some());
                assert_eq!(
                    root.child("General").unwrap().attribute("Version"),
                    Some(["2.0.0", "2.1.0"][slot])
                );
                let action = mixer.action_clip().unwrap();
                assert_eq!(
                    action.find(&["TimeInfo", "Rate"]).unwrap().value.as_f64(),
                    Some(60.)
                );
                assert_eq!(
                    action.find(&["MotionBlend", "BlendEnable"]).unwrap().value,
                    csp_format::cmt::Value::Byte(0)
                );
                if track.kind == csp_format::animation::TrackKind::Cels {
                    let param = action.find(&["AnimInfo", "Param"]).unwrap();
                    assert_eq!(param.attribute("Tag"), Some("12a"));
                    assert_eq!(track.value_map[0].tag, "12a");
                }
            }
        }
        let read = clip_read::read(&bytes, 0, false, &|_, _| {}).unwrap();
        doc.verify(&read).unwrap();
        assert_eq!(read.meta.markers, doc.meta.markers);
        let compatible = clip::encode(&doc, ClipMode::Compatible, &|_| {}).unwrap();
        let plain = clip_read::read(&compatible, 0, false, &|_, _| {}).unwrap();
        doc.verify(&plain).unwrap();
        assert!(plain.meta.camera.is_empty() && plain.meta.markers.is_empty());
        doc.meta.markers = vec![
            (5, "MarkOut".into()),
            (1, "TVPP IMRK 0 4".into()),
            (0, "MarkIn".into()),
        ];
        let labeled = clip::encode(&doc, ClipMode::Full, &|_| {}).unwrap();
        let reopened = csp_format::ClipFile::from_bytes(labeled.clone()).unwrap();
        let a = reopened.animation().unwrap().unwrap();
        let t = a.current_timeline().unwrap();
        assert_eq!(
            t.labels.iter().map(|l| l.frame).collect::<Vec<_>>(),
            [0., 5.]
        );
        assert_eq!(t.tracks[0].labels[0].name, "TVPP IMRK 0 4");
        let restored = convert_bytes(&labeled, Direction::CspToTvp).unwrap();
        let back = tvpp_read::decode_at(&restored, 0, &|_, _| {}).unwrap();
        assert_eq!(
            back.meta.markers,
            [
                (0, "MarkIn".into()),
                (5, "MarkOut".into()),
                (1, "TVPP IMRK 0 4".into())
            ]
        );
        assert_eq!(read.meta.onion, Some((1, 2)));
        assert_eq!(read.meta.name, "Turn");
        assert_eq!(read.meta.camera.len(), 2);
        assert!((read.meta.camera[0].x - 4.).abs() < 0.001);
        assert!((read.meta.camera[1].rotation - 10.).abs() < 0.001);
        let baked = clip_read::read(&bytes, 0, true, &|_, _| {}).unwrap();
        assert!(baked.layers[0].cels.len() > 1);
        assert!(clip_read::read(&bytes, 1, true, &|_, _| {}).is_err());
        doc.layers[0].cels[0] = Cel::new(
            Raster {
                width: 1,
                height: 1,
                rgba: vec![0, 255, 0, 128],
            },
            3,
            2,
        )
        .unwrap();
        assert!(doc.verify(&read).unwrap_err().contains("像素"));
        doc.layers[0].exposures[0] = Blank;
        assert!(doc.verify(&read).unwrap_err().contains("曝光"));
    }

    #[test]
    fn tvp_colors_tag_cel_tracks_without_group_folders() {
        use csp_format::animation::TrackKind;
        let layer = |name: &str, group: &[&str], visible, color| Layer {
            name: name.into(),
            visible,
            opacity: 255,
            blend: 0,
            start: 0,
            meta: LayerMeta {
                group: group.iter().map(|s| s.to_string()).collect(),
                color,
                ..Default::default()
            },
            exposures: vec![Exposure::Blank, Exposure::Cel(0), Exposure::Hold],
            cels: vec![Cel::new(
                Raster {
                    width: 1,
                    height: 1,
                    rgba: vec![255; 4],
                },
                0,
                0,
            )
            .unwrap()],
        };
        let doc = Document {
            width: 8,
            height: 8,
            fps: 24.,
            frames: 3,
            current: 1,
            meta: ProjectMeta {
                camera: vec![CameraKey {
                    x: 3.,
                    y: 4.,
                    zoom: 1.,
                    ..Default::default()
                }],
                markers: vec![(1, "TVPP IMRK 0 4".into())],
                ..Default::default()
            },
            layers: vec![
                layer("top", &["A", "B"], false, Some([12, 150, 255])),
                layer("middle", &["A", "B"], true, Some([12, 150, 255])),
                layer("base", &["A"], true, Some([0, 0, 0])),
                layer("paper", &["A"], true, None),
            ],
        };
        for mode in [ClipMode::Full, ClipMode::Compatible] {
            let bytes = clip::encode(&doc, mode, &|_| {}).unwrap();
            doc.verify(&clip_read::read(&bytes, 0, false, &|_, _| {}).unwrap())
                .unwrap();
            let file = csp_format::ClipFile::from_bytes(bytes).unwrap();
            let anim = file.animation().unwrap().unwrap();
            let timeline = anim.current_timeline().unwrap();
            let mut camera_count = 0;
            let mut source_layers = doc.layers.iter().rev();
            for (l, _) in file.layers.flatten() {
                if !l.kind.is_folder() || l.kind == csp_format::LayerKind::Root {
                    continue;
                }
                let track = timeline.track_for_layer(l.main_id).unwrap();
                let color = if l.row.truthy("LayerUsePaletteColor") {
                    Some(l.color("LayerPalette").unwrap())
                } else {
                    None
                };
                if track.kind == TrackKind::Cels {
                    let source = source_layers.next().unwrap();
                    assert_eq!(l.name, source.name);
                    assert_eq!(color, source.meta.color);
                    if l.name == "top" && mode == ClipMode::Full {
                        assert_eq!(track.labels[0].frame, 1.);
                    }
                    continue;
                }
                assert_eq!(track.kind, TrackKind::Camera);
                assert_eq!(color, None);
                camera_count += 1;
                let open: i64 = file
                    .database()
                    .query_row(
                        "SELECT TrackOpen FROM Track WHERE MainId=?1",
                        [track.main_id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(open, 1);
                assert_eq!(track.clip.as_ref().unwrap().time, (0., 7.5));
                assert!(track.mixers.iter().all(Option::is_some));
            }
            assert!(source_layers.next().is_none());
            assert_eq!(camera_count, usize::from(mode == ClipMode::Full));
            assert_eq!(timeline.tracks.len(), doc.layers.len() + camera_count);
        }
    }

    #[test]
    fn csp_preserves_varying_tvp_exposure_durations() {
        use Exposure::{Blank, Cel as Drawing, Hold};
        let mut first = Cel::new(
            Raster {
                width: 1,
                height: 1,
                rgba: vec![255, 0, 0, 255],
            },
            0,
            0,
        )
        .unwrap();
        first.name = "A".into();
        let mut second = Cel::new(
            Raster {
                width: 1,
                height: 1,
                rgba: vec![0, 255, 0, 255],
            },
            0,
            0,
        )
        .unwrap();
        second.name = "B".into();
        let doc = Document {
            meta: Default::default(),
            width: 1,
            height: 1,
            fps: 24.,
            frames: 8,
            current: 0,
            layers: vec![Layer {
                meta: Default::default(),
                name: "Animated paper".into(),
                visible: true,
                opacity: 255,
                blend: 0,
                start: 0,
                exposures: vec![
                    Drawing(0),
                    Drawing(0),
                    Hold,
                    Hold,
                    Hold,
                    Blank,
                    Drawing(1),
                    Drawing(1),
                ],
                cels: vec![first, second],
            }],
        };
        let bytes = clip::encode(&doc, ClipMode::Full, &|_| {}).unwrap();
        let read = clip_read::read(&bytes, 0, false, &|_, _| {}).unwrap();
        assert_eq!(read.frames, 8);
        assert_eq!(read.layers.len(), 1);
        assert_eq!(read.layers[0].exposures, doc.layers[0].exposures);
    }

    #[test]
    fn negative_repeat_hold_and_audio_references() {
        use Exposure::{Blank, Cel as Drawing, Hold};
        let mut layer = Layer {
            meta: LayerMeta {
                pre: 1,
                post: 3,
                ..Default::default()
            },
            name: "test".into(),
            visible: true,
            opacity: 255,
            blend: 0,
            start: 2,
            exposures: vec![Drawing(0), Blank, Drawing(1)],
            cels: vec![],
        };
        assert_eq!(
            layer.timeline(7).unwrap(),
            [Blank, Drawing(1), Drawing(0), Blank, Drawing(1), Hold, Hold]
        );
        layer.meta.pre = 2;
        assert_eq!(layer.timeline(3).unwrap(), [Drawing(1), Blank, Drawing(0)]);
        assert!(preflight(b"not an image").is_err());
    }

    #[test]
    fn invalid_files_are_not_wrapped() {
        assert!(convert_bytes(b"payload", Direction::TvpToCsp).is_err());
        assert!(convert_bytes(b"CSFCHUNK", Direction::CspToTvp).is_err());
        assert!(convert_bytes(b"CSFCHUNK", Direction::TvpToCsp).is_err());
    }

    #[test]
    fn legacy_archives_restore_only_the_original_kind() {
        let original = b"CSFCHUNK\0legacy";
        let mut wrapped = build_container(original, Direction::CspToTvp);
        assert_eq!(
            convert_bytes(&wrapped, Direction::TvpToCsp).unwrap(),
            original
        );
        assert!(convert_bytes(&wrapped, Direction::CspToTvp).is_err());
        *wrapped.last_mut().unwrap() ^= 1;
        assert!(matches!(
            parse_container(&wrapped),
            Err(TransferError::MalformedContainer(_))
        ));
    }

    #[test]
    fn publish_complete_project_or_keep_destination_untouched() {
        let dir = std::env::temp_dir().join(format!(
            "pt-save-{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("动画 01.clip");
        let source = b"CSFCHUNK\0legacy";
        let wrapped = build_container(source, Direction::CspToTvp);
        let save = || save_part(&wrapped, &path, Direction::TvpToCsp, 0);
        assert!(save_part(b"bad", &path, Direction::TvpToCsp, 0).is_err());
        assert!(!path.exists());
        save().unwrap();
        assert_eq!(fs::read(&path).unwrap(), source);
        fs::write(&path, b"keep me").unwrap();
        assert!(save().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep me");
        fs::write(&path, b"").unwrap();
        assert!(save().is_err());
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        fs::remove_file(&path).unwrap();
        let report = path.with_extension("clip.transfer.json");
        fs::write(&report, b"old report").unwrap();
        assert_eq!(
            fidelity::check_destination(&path, true).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&report).unwrap(), b"old report");
        fs::remove_file(report).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn detects_reference_signatures() {
        assert_eq!(detect_kind(b"CSFCHUNK\0\0"), FileKind::Csp);
        assert_eq!(
            detect_kind(&[
                0x33, 0x84, 0x78, 0x0e, 0xbc, 0x40, 0x11, 0xd7, 0x85, 0xaf, 0x00, 0x10, 0x5a, 0xaf,
                0xaa, 0xab,
            ]),
            FileKind::Tvp
        );
    }
}
