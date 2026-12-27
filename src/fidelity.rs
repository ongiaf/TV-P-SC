//! Save only verified projects. Preserve metadata that has no reliable native mapping
//! in a neighbouring report, without following any paths embedded in an input.
use crate::{Document, Exposure, Layer, TransferError};
use base64::{engine::general_purpose::STANDARD, Engine};
use csp_format::RgbaImage;
use serde_json::json;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

fn companion(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

// Never expose an empty or partially written project. The destination must
// still be free at publication, even after a long-running conversion.
fn create(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let write = || -> io::Result<()> {
        if bytes.is_empty() {
            return Err(io::Error::other("不能保存空文件"));
        }
        let tmp = path.with_file_name(format!(
            ".tvpsc-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::File::create_new(&tmp)?;
        let result = (|| -> io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            verify_saved(&tmp, bytes)?;
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            {
                use rustix::fs::{renameat_with, RenameFlags, CWD};
                renameat_with(CWD, &tmp, CWD, path, RenameFlags::NOREPLACE)?;
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            {
                fs::hard_link(&tmp, path)?;
                let _ = fs::remove_file(&tmp);
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result?;
        verify_saved(path, bytes)
    };
    write().map_err(|e| io::Error::new(e.kind(), format!("保存 {} 失败：{e}", path.display())))
}

fn verify_saved(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::File::open(path)?;
    if file.metadata()?.len() != bytes.len() as u64 {
        return Err(io::Error::other("文件大小与转换结果不符"));
    }
    let mut buf = [0; 32768];
    for chunk in bytes.chunks(buf.len()) {
        file.read_exact(&mut buf[..chunk.len()])?;
        if &buf[..chunk.len()] != chunk {
            return Err(io::Error::other("磁盘内容与转换结果不符"));
        }
    }
    Ok(())
}

pub(crate) fn check_destination(path: &Path, report: bool) -> io::Result<()> {
    let check = |name: &Path| match fs::symlink_metadata(name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} 已存在，请换一个文件名", name.display()),
        )),
    };
    check(path)?;
    if report {
        check(&companion(path, ".transfer.json"))?;
    }
    Ok(())
}

// Limit the added data, not the original log or its layer metadata. Share the
// remaining budget so a dense painting cannot crowd out every later layer.
const PREVIEW_BUDGET: usize = 8 * 1024 * 1024;

fn thumbnail(layer: &Layer, limit: usize) -> Option<(usize, String)> {
    let (index, cel) = layer.exposures.iter().find_map(|e| match *e {
        Exposure::Cel(i) => layer.cels.get(i).filter(|c| c.width > 0).map(|c| (i, c)),
        _ => None,
    })?;
    if limit < 128 {
        return None;
    }
    // Work from one tightly cropped drawing, never a full-canvas raster.
    let source = RgbaImage {
        width: cel.width,
        height: cel.height,
        pixels: cel.pixels().ok()?,
    };
    let scale = 92. / source.width.max(source.height) as f64;
    let small = source.resize_area(
        (source.width as f64 * scale).round().max(1.) as u32,
        (source.height as f64 * scale).round().max(1.) as u32,
    );
    let mut tile = RgbaImage::new(96, 96);
    tile.paste(
        &small,
        (96 - small.width) as i64 / 2,
        (96 - small.height) as i64 / 2,
    );
    for (i, pixel) in tile.pixels.chunks_exact_mut(4).enumerate() {
        let grey: u32 = if (i / 96 / 8 + i % 96 / 8) % 2 == 0 {
            248
        } else {
            225
        };
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * alpha + grey * (255 - alpha) + 127) / 255) as u8;
        }
        pixel[3] = 255;
    }
    loop {
        let png = tile.to_png().ok()?;
        let prefix = "data:image/png;base64,";
        let size = prefix.len() + png.len().div_ceil(3) * 4;
        if size <= limit {
            let mut uri = String::with_capacity(size);
            uri.push_str(prefix);
            STANDARD.encode_string(&png, &mut uri);
            return Some((index, uri));
        }
        if tile.width <= 12 {
            return None;
        }
        tile = tile.halve();
    }
}

fn layer_report(layer: &Layer, budget: &mut usize, remaining: usize) -> serde_json::Value {
    let (mut holds, mut blanks) = (0usize, 0usize);
    for exposure in &layer.exposures {
        match exposure {
            Exposure::Hold => holds += 1,
            Exposure::Blank => blanks += 1,
            Exposure::Cel(_) => {}
        }
    }
    let mut entry = json!({
        "layer":layer.name, "group":layer.meta.group, "locked":layer.meta.locked, "color":layer.meta.color,
        "visible":layer.visible, "opacity":layer.opacity, "clipping":layer.meta.clipping,
        "blend":layer.blend, "start":layer.start, "pre":layer.meta.pre, "post":layer.meta.post,
        "drawings":layer.cels.iter().map(|c| &c.name).collect::<Vec<_>>(),
        "exposure": { "frames":layer.exposures.len(), "holds":holds, "blanks":blanks,
            "keys":layer.exposures.len() - holds - blanks },
    });
    if let Some((index, uri)) = thumbnail(layer, *budget / remaining) {
        *budget -= uri.len();
        entry["thumbnail"] = serde_json::Value::String(uri);
        entry["thumbnail_drawing"] = index.into();
    }
    entry
}

pub(crate) fn save(
    path: &Path,
    bytes: &[u8],
    doc: Option<&Document>,
    mode: crate::ClipMode,
) -> Result<(String, Option<serde_json::Value>), TransferError> {
    let Some(doc) = doc else {
        create(path, bytes)?;
        return Ok(("已还原原工程".into(), None));
    };
    let mut budget = PREVIEW_BUDGET;
    let layers: Vec<_> = doc
        .layers
        .iter()
        .enumerate()
        .map(|(i, layer)| layer_report(layer, &mut budget, doc.layers.len() - i))
        .collect();
    let camera: Vec<_> = doc
        .meta
        .camera
        .iter()
        .map(|k| json!({"frame":k.frame,"x":k.x,"y":k.y,"zoom":k.zoom,"rotation":k.rotation}))
        .collect();
    let mut report = json!({"name":doc.meta.name,"fps":doc.fps,"frames":doc.frames,"current":doc.current,
        "dpi":doc.meta.dpi,"markers":doc.meta.markers,"onion":doc.meta.onion,"camera":camera,
        "width":doc.width,"height":doc.height,"output_bytes":bytes.len(),
        "audio_references":doc.meta.audio,"icc_bytes":doc.meta.icc.len(),
        "verification":{"frames":doc.frames,"scope":"layer exposures and premultiplied RGBA after import; not vendor rendering"}});
    report["layers"] = serde_json::Value::Array(layers);
    if mode == crate::ClipMode::Compatible {
        report["clip_compatibility"] = true.into();
    }
    let report_path = companion(path, ".transfer.json");
    let profile = companion(path, ".icc");
    create(
        &report_path,
        &serde_json::to_vec_pretty(&report).map_err(std::io::Error::other)?,
    )?;
    if !doc.meta.icc.is_empty() {
        if let Err(e) = create(&profile, &doc.meta.icc) {
            let _ = fs::remove_file(&report_path);
            return Err(e.into());
        }
    }
    if let Err(e) = create(path, bytes) {
        let _ = fs::remove_file(report_path);
        if !doc.meta.icc.is_empty() {
            let _ = fs::remove_file(profile);
        }
        return Err(e.into());
    }
    Ok((
        format!(
            "内部回读：已核对 {} 层、{} 帧的曝光和像素，未验证原厂软件能否打开；详见 .transfer.json",
            doc.layers.len(),
            doc.frames
        ),
        Some(report),
    ))
}
