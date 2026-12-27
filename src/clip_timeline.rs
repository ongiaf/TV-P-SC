//! CSP animation timeline installation.
//!
//! `ClipFile::create` gives us the canvas and layer tree, but animation tables
//! are optional and are not created until a project uses a timeline.  This
//! module adds the small, native schema CSP uses for one timeline and writes a
//! cel track for each animation folder.  Mixer 0100 and 0110 are both emitted
//! because CSP files commonly carry both precisions.

use csp_format::{cmt, ClipFile};

use crate::Document;

/// Install a CSP timeline and cel tracks.
///
/// `tracks` contains `(animation_folder_main_id, keys)` where each key is an
/// absolute, zero-based frame and the direct child cel's name.  An empty cel
/// name is an explicit blank exposure. Existing timeline tables are replaced
/// only when absent; this function is intended for a newly-created canvas.
pub(crate) fn install(
    file: &mut ClipFile,
    doc: &Document,
    tracks: &[(i64, Vec<(i64, String)>)],
    camera: Option<i64>,
    mode: crate::ClipMode,
) -> Result<(), String> {
    if doc.width == 0 || doc.height == 0 || doc.frames == 0 {
        return Err("timeline requires a non-empty canvas and frame range".into());
    }
    if !(doc.fps.is_finite() && doc.fps > 0.0 && doc.fps <= 240.0) {
        return Err(format!("frame rate {} out of range", doc.fps));
    }
    let frame_end = i64::from(doc.frames);
    let current = i64::from(doc.current.min(doc.frames.saturating_sub(1)));
    ensure_animation_folder_column(file.database())?;
    file.database()
        .execute_batch(
        "CREATE TABLE IF NOT EXISTS TimeLine(
             _PW_ID INTEGER PRIMARY KEY AUTOINCREMENT, MainId INTEGER, BankId INTEGER,
             NextTimeLine INTEGER, NextScenario INTEGER, FirstTrack INTEGER, TimeLineUuid BLOB,
             TimeLineName TEXT, SceneIndexForName INTEGER, CutIndexForName INTEGER,
             CurrentFrame REAL, FrameRate REAL, StartFrame REAL, EndFrame REAL,
             GuidelineFrameRate INTEGER, LabelFirstIndex INTEGER, SmallestStartFrame REAL, BiggestEndFrame REAL
         );
         CREATE INDEX IF NOT EXISTS idxTimeLine ON TimeLine(MainId);
         CREATE TABLE IF NOT EXISTS Track(
             _PW_ID INTEGER PRIMARY KEY AUTOINCREMENT, MainId INTEGER, BankId INTEGER, ItemId INTEGER,
             TrackNextIndex INTEGER, TrackActionMixerSize INTEGER, TrackActionMixer BLOB,
             TrackActionMixer2Size INTEGER, TrackActionMixer2 BLOB, TrackValueMap BLOB,
             TrackOpen INTEGER, TrackContentOpen INTEGER, TrackUuid BLOB, LayerUuidWithTrack BLOB,
             TrackKind INTEGER, TrackOptionFlag INTEGER, TrackLabelFirstIndex INTEGER
         );
         CREATE INDEX IF NOT EXISTS idxTrack ON Track(MainId);
         ALTER TABLE Canvas ADD COLUMN TimeLineFrameDisplay INTEGER;
         ALTER TABLE Canvas ADD COLUMN TimeLineEditMode INTEGER;
         ALTER TABLE Canvas ADD COLUMN TimeLineUseNameFormat INTEGER;
         ALTER TABLE Canvas ADD COLUMN TimeLineNameFormat INTEGER;
         ALTER TABLE Canvas ADD COLUMN TimeLineResizeQuality INTEGER;
         UPDATE Canvas SET TimeLineFrameDisplay=1, TimeLineEditMode=1, TimeLineUseNameFormat=0,
             TimeLineNameFormat=0, TimeLineResizeQuality=3;",
    )
    .map_err(|e| format!("create animation schema: {e}"))?;

    // NewCanvas already supplies both scheme registries, including animation.
    let timeline_id = 1_i64;
    let track_count = tracks.len() + usize::from(camera.is_some());
    let first_track = i64::from(track_count > 0);
    file.database().execute(
        "INSERT INTO TimeLine(MainId,NextTimeLine,FirstTrack,TimeLineName,FrameRate,StartFrame,EndFrame,
             CurrentFrame,BiggestEndFrame,LabelFirstIndex,BankId,TimeLineUuid,GuidelineFrameRate,SmallestStartFrame,
             NextScenario,SceneIndexForName,CutIndexForName)
         VALUES (?1,0,?2,'Timeline',?3,0,?4,?5,?4,0,2,?6,6,0,0,1,1)",
        (timeline_id, first_track, doc.fps, frame_end, current,csp_format::edit::new_uuid().as_slice()),
    ).map_err(|e| format!("insert timeline: {e}"))?;
    for (index, (folder_id, raw_keys)) in tracks.iter().enumerate() {
        let node = file
            .layers
            .root
            .find(*folder_id)
            .ok_or_else(|| format!("animation folder {folder_id} does not exist"))?;
        let uuid = node
            .layer
            .uuid
            .as_deref()
            .ok_or_else(|| format!("animation folder {folder_id} has no LayerUuid"))?;
        let uuid =
            parse_uuid(uuid).ok_or_else(|| format!("invalid LayerUuid for folder {folder_id}"))?;
        let children = &node.children;
        let mut keys = raw_keys.clone();
        keys.sort_by_key(|(frame, _)| *frame);
        // Keep the source's first key and every explicit frame boundary. The
        // constant interpolation holds between boundaries without shortening
        // or stretching TVP exposures.
        keys.dedup_by_key(|(frame, _)| *frame);
        for (frame, _) in &keys {
            if *frame < 0 || *frame >= frame_end {
                return Err(format!("track frame {frame} outside 0..{frame_end}"));
            }
        }
        let keys = if keys.is_empty() {
            vec![(0, String::new())]
        } else {
            keys
        };
        file.database()
            .execute(
                "UPDATE Layer SET AnimationFolder = 1 WHERE MainId = ?1",
                [*folder_id],
            )
            .map_err(|e| format!("mark animation folder {folder_id}: {e}"))?;
        let track_id = first_track + index as i64;
        let next_track = if index + 1 < track_count {
            track_id + 1
        } else {
            0
        };
        let selected = keys
            .partition_point(|(f, _)| *f <= current)
            .saturating_sub(1);
        let mixers = make_mixers(&keys, children, frame_end, doc.fps, selected)?;
        let active = children
            .iter()
            .find(|child| child.layer.name == keys[selected].1)
            .ok_or_else(|| format!("Missing current cel on track {folder_id}"))?;
        if node.layer.visible {
            file.database()
                .execute(
                    "UPDATE Canvas SET CanvasCurrentLayer=?1",
                    [active.layer.main_id],
                )
                .map_err(|e| e.to_string())?;
        }
        let value_map = make_value_map(&keys[selected..], children);
        let mixer_a_id = csp_format::edit::new_external_id();
        let mixer_b_id = csp_format::edit::new_external_id();
        file.set_external(&mixer_a_id, mixers.0);
        file.set_external(&mixer_b_id, mixers.1);
        file.database().execute(
            "INSERT INTO Track(MainId,ItemId,TrackNextIndex,TrackKind,LayerUuidWithTrack,
                 TrackActionMixer,TrackActionMixerSize,TrackActionMixer2,TrackActionMixer2Size,
                 TrackValueMap,TrackLabelFirstIndex,BankId,TrackUuid,TrackOptionFlag,TrackOpen,TrackContentOpen)
             VALUES (?1,?2,?3,2000,?4,?5,?6,?7,?8,?9,0,2,?10,768,0,0)",
            (
                track_id,
                timeline_id,
                next_track,
                uuid.to_vec(),
                mixer_a_id.as_bytes().to_vec(),
                mixers.2,
                mixer_b_id.as_bytes().to_vec(),
                mixers.3,
                value_map,
                csp_format::edit::new_uuid().as_slice(),
            ),
        )
        .map_err(|e| format!("insert track {folder_id}: {e}"))?;
    }
    if let Some(id) = camera {
        install_camera(file, id, doc, track_count as i64)?;
    }
    let db = file.database();
    if !doc.meta.name.is_empty() {
        db.execute("UPDATE TimeLine SET TimeLineName=?1", [&doc.meta.name])
            .map_err(|e| e.to_string())?;
    }
    let labels = if mode == crate::ClipMode::Full {
        install_labels(db, doc, tracks.len()).map_err(|e| format!("CLIP labels: {e}"))?
    } else {
        0
    };
    if let Some((prev, next)) = doc.meta.onion {
        for column in [
            "OnionSkinStatus",
            "OnionSkinSettingRegisted",
            "OnionSkinPrevDisplayCount",
            "OnionSkinNextDisplayCount",
        ] {
            if !csp_format::database::has_column(db, "Canvas", column).map_err(|e| e.to_string())? {
                db.execute(
                    &format!("ALTER TABLE Canvas ADD COLUMN {column} INTEGER"),
                    [],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        db.execute("UPDATE Canvas SET OnionSkinStatus=1,OnionSkinSettingRegisted=1,OnionSkinPrevDisplayCount=?1,OnionSkinNextDisplayCount=?2",(prev,next)).map_err(|e|e.to_string())?;
    }
    for (table, count) in [
        ("TimeLine", 1),
        ("Track", track_count as i64),
        ("TimeLineLabel", labels),
    ] {
        file.database()
            .execute(
                "UPDATE ElemScheme SET MaxIndex=?1 WHERE TableName=?2",
                (count, table),
            )
            .map_err(|e| e.to_string())?;
    }
    file.database()
        .execute(
            "UPDATE AnimationCutBank SET FirstTimeLine = ?1, CurrentIndex = 0, Enable = 1
         WHERE MainId = (SELECT MIN(MainId) FROM AnimationCutBank)",
            [timeline_id],
        )
        .map_err(|e| format!("enable animation bank: {e}"))?;
    file.reload()
        .map_err(|e| format!("reload animation layers: {e}"))?;
    Ok(())
}

// TVPaint numbers layers top-first; we inserted CSP tracks bottom-first.
// Each track owns its own chain. Only project-wide marks belong on track 0.
fn install_labels(
    db: &csp_format::rusqlite::Connection,
    doc: &Document,
    tracks: usize,
) -> csp_format::rusqlite::Result<i64> {
    let mut chains = std::collections::BTreeMap::<usize, Vec<_>>::new();
    for (frame, name) in &doc.meta.markers {
        if *frame >= doc.frames {
            continue;
        }
        let track = match crate::animation::image_mark(name) {
            Some((layer, _)) if layer < tracks => tracks - layer,
            Some(_) => continue,
            None => 0,
        };
        chains.entry(track).or_default().push((*frame, name));
    }
    if chains.is_empty() {
        return Ok(0);
    }
    db.execute_batch(
        "CREATE TABLE TimeLineLabel(_PW_ID INTEGER PRIMARY KEY AUTOINCREMENT,
        MainId INTEGER,BankId INTEGER,ItemId INTEGER,TrackId INTEGER,LabelNextIndex INTEGER,
        LabelName TEXT,LabelFrame REAL,LabelType INTEGER,LabelLength REAL);
        CREATE INDEX idxTimeLineLabel ON TimeLineLabel(MainId);",
    )?;
    let mut insert = db.prepare("INSERT INTO TimeLineLabel(MainId,BankId,ItemId,TrackId,LabelNextIndex,LabelName,LabelFrame,LabelType) VALUES(?1,2,1,?2,?3,?4,?5,?6)")?;
    let mut id = 0i64;
    for (track, mut labels) in chains {
        labels.sort_by_key(|entry| entry.0);
        if track == 0 {
            db.execute("UPDATE TimeLine SET LabelFirstIndex=?1", [id + 1])?;
        } else {
            db.execute(
                "UPDATE Track SET TrackLabelFirstIndex=?1 WHERE MainId=?2",
                (id + 1, track as i64),
            )?;
        }
        for (i, (frame, label)) in labels.iter().enumerate() {
            id += 1;
            let next = if i + 1 == labels.len() { 0 } else { id + 1 };
            insert.execute((
                id,
                track as i64,
                next,
                *label,
                *frame,
                i64::from(track != 0),
            ))?;
        }
    }
    Ok(id)
}

// CSP stores the output-to-canvas transform. Its rotation is the negative
// of TVPaint's canvas-to-output rotation. Both versions must carry the keys.
fn install_camera(file: &mut ClipFile, folder: i64, doc: &Document, id: i64) -> Result<(), String> {
    use cmt::{Node, Value};
    let times = doc
        .meta
        .camera
        .iter()
        .map(|k| k.frame * 60. / doc.fps)
        .collect::<Vec<_>>();
    let build = |version: &str| {
        let mut anim = Node::new("AnimInfo", Value::Null);
        let center = [doc.width as f64 / 2., doc.height as f64 / 2.];
        let mut origin = Node::new(
            "Param",
            if version == "0110" {
                Value::Double2(center)
            } else {
                Value::Float2(center.map(|v| v as f32))
            },
        );
        origin
            .attributes
            .push(("Name".into(), "ImageCenter".into()));
        anim.children.push(origin);
        let numbers = |xs: Vec<f64>| {
            if version == "0110" {
                Value::DoubleArray(xs)
            } else {
                Value::SingleArray(xs.into_iter().map(|v| v as f32).collect())
            }
        };
        for (kind, axis) in [
            ("ImagePosition", "X"),
            ("ImagePosition", "Y"),
            ("ImageRotation", ""),
            ("ImageScale", ""),
        ] {
            let values = doc
                .meta
                .camera
                .iter()
                .map(|k| match (kind, axis) {
                    ("ImagePosition", "X") => k.x,
                    ("ImagePosition", "Y") => k.y,
                    ("ImageScale", _) => k.zoom * 100.,
                    _ => -k.rotation,
                })
                .collect();
            let mut curve = Node::new("FCurve", Value::Null);
            curve.attributes.push(("Type".into(), kind.into()));
            if !axis.is_empty() {
                curve.attributes.push(("Axis".into(), axis.into()));
            }
            curve.children = vec![
                Node::new("Frame", numbers(times.clone())),
                Node::new("Value", numbers(values)),
                Node::new("LeftSlope", numbers(vec![0.; times.len()])),
                Node::new("RightSlope", numbers(vec![0.; times.len()])),
                Node::new(
                    "Interp",
                    Value::StringArray(vec!["Linear".into(); times.len()]),
                ),
            ];
            anim.children.push(curve);
        }
        mixer_document(version, doc.frames as f64 * 60. / doc.fps, anim)
    };
    let a = build("0100").to_bytes().map_err(|e| e.to_string())?;
    let precise = build("0110");
    let clip = csp_format::animation::Clip::from_document(&precise).map_err(|e| e.to_string())?;
    let t = doc.current.min(doc.frames - 1) as f64 * 60. / doc.fps;
    let value = |kind, axis| {
        clip.value(kind, axis, t)
            .ok_or_else(|| format!("Missing camera {kind}"))
    };
    use csp_format::animation::{value_map_bytes, MapEntry, MapValue};
    let entry = |name: &str, value| MapEntry {
        name: name.into(),
        tag: String::new(),
        value,
    };
    let map = value_map_bytes(&[
        entry(
            "ImageCenter",
            MapValue::Pair([doc.width as f64 / 2., doc.height as f64 / 2.]),
        ),
        entry(
            "ImagePosition",
            MapValue::Pair([
                value("ImagePosition", Some("X"))?,
                value("ImagePosition", Some("Y"))?,
            ]),
        ),
        entry(
            "ImageRotation",
            MapValue::Double(value("ImageRotation", None)?),
        ),
        entry("ImageScale", MapValue::Double(value("ImageScale", None)?)),
    ]);
    let b = precise.to_bytes().map_err(|e| e.to_string())?;
    let uuid = file
        .layers
        .get(folder)
        .and_then(|l| l.uuid.as_deref())
        .and_then(parse_uuid)
        .ok_or("Missing camera UUID")?;
    let ids = [
        csp_format::edit::new_external_id(),
        csp_format::edit::new_external_id(),
    ];
    file.set_external(&ids[0], cmt::pack(&a).map_err(|e| e.to_string())?);
    file.set_external(&ids[1], cmt::pack(&b).map_err(|e| e.to_string())?);
    file.database()
        .execute(
            "INSERT INTO Track(MainId,ItemId,BankId,TrackNextIndex,TrackKind,LayerUuidWithTrack,
        TrackActionMixer,TrackActionMixerSize,TrackActionMixer2,TrackActionMixer2Size,TrackUuid,
        TrackLabelFirstIndex,TrackOptionFlag,TrackOpen,TrackContentOpen,TrackValueMap)
        VALUES (?1,1,2,0,2005,?2,?3,?4,?5,?6,?7,0,256,1,0,?8)",
            (
                id,
                uuid.as_slice(),
                ids[0].as_bytes(),
                a.len() as i64,
                ids[1].as_bytes(),
                b.len() as i64,
                csp_format::edit::new_uuid().as_slice(),
                map,
            ),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn ensure_animation_folder_column(db: &csp_format::rusqlite::Connection) -> Result<(), String> {
    let mut statement = db
        .prepare("PRAGMA table_info(Layer)")
        .map_err(|e| format!("inspect Layer schema: {e}"))?;
    let mut rows = statement
        .query([])
        .map_err(|e| format!("inspect Layer columns: {e}"))?;
    let mut has_column = false;
    while let Some(row) = rows
        .next()
        .map_err(|e| format!("inspect Layer columns: {e}"))?
    {
        let name: String = row.get(1).map_err(|e| format!("read Layer column: {e}"))?;
        if name == "AnimationFolder" {
            has_column = true;
            break;
        }
    }
    drop(rows);
    drop(statement);
    if !has_column {
        db.execute(
            "ALTER TABLE Layer ADD COLUMN AnimationFolder INTEGER DEFAULT NULL",
            [],
        )
        .map_err(|e| format!("add Layer.AnimationFolder: {e}"))?;
    }
    Ok(())
}

fn parse_uuid(text: &str) -> Option<[u8; 16]> {
    let compact: String = text.chars().filter(|c| *c != '-').collect();
    if compact.len() != 32 || !compact.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0_u8; 16];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&compact[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn make_mixers(
    keys: &[(i64, String)],
    children: &[csp_format::model::LayerNode],
    frame_end: i64,
    fps: f64,
    selected: usize,
) -> Result<(Vec<u8>, Vec<u8>, i64, i64), String> {
    let ticks_end = frame_end as f64 * 60.0 / fps;
    let frames: Vec<f64> = keys
        .iter()
        .map(|(frame, _)| *frame as f64 * 60.0 / fps)
        .collect();
    let values: Vec<f64> = keys
        .iter()
        .map(|(_, name)| {
            if name.is_empty() {
                -1.0
            } else {
                children
                    .iter()
                    .position(|child| child.layer.name == *name)
                    .map(|index| index as f64)
                    .unwrap_or(-1.0)
            }
        })
        .collect();
    let tags: Vec<String> = keys.iter().map(|(_, name)| name.clone()).collect();
    let build = |version| {
        let anim = cel_animation(version, &frames, &values, &tags, selected);
        mixer_document(version, ticks_end, anim)
    };
    let a = build("0100");
    let b = build("0110");
    let a = a
        .to_bytes()
        .map_err(|e| format!("encode 0100 mixer: {e}"))?;
    let b = b
        .to_bytes()
        .map_err(|e| format!("encode 0110 mixer: {e}"))?;
    let a_size = i64::try_from(a.len()).map_err(|_| "0100 mixer too large".to_owned())?;
    let b_size = i64::try_from(b.len()).map_err(|_| "0110 mixer too large".to_owned())?;
    Ok((
        cmt::pack(&a).map_err(|e| format!("pack 0100 mixer: {e}"))?,
        cmt::pack(&b).map_err(|e| format!("pack 0110 mixer: {e}"))?,
        a_size,
        b_size,
    ))
}

fn cel_animation(
    version: &str,
    frames: &[f64],
    values: &[f64],
    tags: &[String],
    selected: usize,
) -> cmt::Node {
    let numbers = |values: &[f64]| {
        if version == "0110" {
            cmt::Value::DoubleArray(values.to_vec())
        } else {
            cmt::Value::SingleArray(values.iter().map(|value| *value as f32).collect())
        }
    };
    let mut param = cmt::Node::new("Param", cmt::Value::Int32(values[selected] as i32));
    param
        .attributes
        .push(("Name".into(), "ImageCelName".into()));
    param
        .attributes
        .push(("Tag".into(), tags[selected].clone()));
    let mut curve = cmt::Node::new("FCurve", cmt::Value::Null);
    curve
        .attributes
        .push(("Type".into(), "ImageCelName".into()));
    curve.children = vec![
        cmt::Node::new("Frame", numbers(frames)),
        cmt::Node::new("Value", numbers(values)),
        cmt::Node::new("LeftSlope", numbers(&vec![0.0; frames.len()])),
        cmt::Node::new("RightSlope", numbers(&vec![0.0; frames.len()])),
        cmt::Node::new(
            "Interp",
            cmt::Value::StringArray(vec!["Constant".into(); frames.len()]),
        ),
        cmt::Node::new(
            "ReviseConstant",
            cmt::Value::ByteArray(vec![1; frames.len()]),
        ),
        cmt::Node::new("Tag", cmt::Value::StringArray(tags.to_vec())),
    ];
    let mut anim = cmt::Node::new("AnimInfo", cmt::Value::Null);
    anim.children = vec![param, curve];
    anim
}

// Match the envelope of both mixer versions in a CSP-saved animation. The
// library's curve reader skips the version, blending and clock records.
fn mixer_document(version: &str, end: f64, anim: cmt::Node) -> cmt::Document {
    use cmt::{Node, Value};
    let branch = |name: &str, children| {
        let mut node = Node::new(name, Value::Null);
        node.children = children;
        node
    };
    let rate = || Node::new("Rate", Value::Double(60.));
    let range = |name| {
        branch(
            name,
            vec![
                Node::new("Start", Value::Double(0.)),
                Node::new("End", Value::Double(end)),
                rate(),
            ],
        )
    };
    let blend = branch(
        "MotionBlend",
        vec![
            Node::new("ShiftBlend", Value::Double(-0.)),
            Node::new("NextBlend", Value::Double(0.)),
            Node::new("BlendEnable", Value::Byte(0)),
        ],
    );
    let mut action = branch(
        "ActionNodeClip",
        vec![
            range("TimeClip"),
            range("MotionClip"),
            blend,
            branch("TimeInfo", vec![rate()]),
            anim,
        ],
    );
    action.attributes.push(("Name".into(), String::new()));
    let mut general = branch("General", vec![action]);
    let revision = if version == "0100" { "2.0.0" } else { "2.1.0" };
    general.attributes.push(("Version".into(), revision.into()));
    let info = branch(
        "Version-Information",
        vec![
            Node::new("Software", Value::String("CLIP STUDIO".into())),
            Node::new("Version", Value::String("2.1.0".into())),
        ],
    );
    let mut root = branch("celsysdocument", vec![info, general]);
    root.attributes.push(("version".into(), "1.0.0".into()));
    cmt::Document {
        version: version.into(),
        root,
    }
}

fn make_value_map(keys: &[(i64, String)], children: &[csp_format::model::LayerNode]) -> Vec<u8> {
    let Some((_, name)) = keys.first() else {
        return Vec::new();
    };
    let index = children
        .iter()
        .position(|child| child.layer.name == *name)
        .unwrap_or(0) as i32;
    csp_format::animation::value_map_bytes(&[csp_format::animation::MapEntry {
        name: "ImageCelName".into(),
        tag: name.clone(),
        value: csp_format::animation::MapValue::Int(index),
    }])
}
