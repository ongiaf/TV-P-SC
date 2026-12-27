//! Paginate the report so a long animation never mounts thousands of NSH rows.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};

const PAGE: usize = 12;

fn number(v: &Value) -> String {
    v.as_f64().map_or_else(|| "—".into(), |n| n.to_string())
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn names(v: &Value) -> String {
    items(v)
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}
fn behavior(v: &Value) -> String {
    match v.as_u64() {
        Some(0) => "无".into(),
        Some(1) => "循环".into(),
        Some(2) => "往返".into(),
        Some(3) => "保持".into(),
        _ => number(v),
    }
}
fn layer_name(layer: &Value) -> &str {
    layer["layer"]
        .as_str()
        .filter(|n| !n.is_empty())
        .unwrap_or("未命名")
}

fn layer_state(layer: &Value) -> String {
    let mut details = Vec::new();
    match layer["visible"].as_bool() {
        Some(true) => details.push("可见".to_owned()),
        Some(false) => details.push("隐藏".to_owned()),
        None => {}
    }
    match layer["locked"].as_bool() {
        Some(true) => details.push("已锁定".to_owned()),
        Some(false) => details.push("未锁定".to_owned()),
        None => {}
    }
    if let Some(a) = layer["opacity"].as_f64() {
        details.push(format!("不透明度 {:.0}%", a * 100. / 255.));
    }
    details.push(format!("{} 张动画纸", items(&layer["drawings"]).len()));
    details.join("  ·  ")
}

fn layer_text(layer: &Value) -> (String, String) {
    let group = names(&layer["group"]);
    let name = layer_name(layer);
    let title = if group.is_empty() {
        name.into()
    } else {
        format!("{group} / {name}")
    };
    let mut details = vec![
        format!("起始帧 {}", number(&layer["start"])),
        format!("混合模式 {}", number(&layer["blend"])),
        format!(
            "前 / 后：{} / {}",
            behavior(&layer["pre"]),
            behavior(&layer["post"])
        ),
    ];
    if layer["clipping"] == true {
        details.push("剪贴".into());
    }
    if let [r, g, b] = items(&layer["color"]) {
        details.push(format!("色标 {r}, {g}, {b}"));
    }
    (title, details.join("   ·   "))
}

// A report can come from another person. Never pass a path or a URL from
// it to the image loader, and bound decoding to a thumbnail, not a canvas.
fn preview(layer: &Value) -> Option<ImageSrc> {
    let encoded = layer["thumbnail"]
        .as_str()?
        .strip_prefix("data:image/png;base64,")?;
    if encoded.len() > 64 * 1024 {
        return None;
    }
    let png = STANDARD.decode(encoded).ok()?;
    let w = u32::from_be_bytes(png.get(16..20)?.try_into().ok()?);
    let h = u32::from_be_bytes(png.get(20..24)?.try_into().ok()?);
    if w == 0 || w != h || w > 96 || &png[..16] != b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR" {
        return None;
    }
    let tile = csp_format::RgbaImage::from_png(&png).ok()?;
    Some(ImageSrc::rgba(tile.width, tile.height, tile.pixels))
}

fn layer_info(layer: &Value, metadata: &str) -> View {
    let exposure = &layer["exposure"];
    let summary = if exposure.is_object() {
        format!(
            "曝光 {} 帧   ·   指定 {}   ·   延长 {}   ·   空白 {}",
            number(&exposure["frames"]),
            number(&exposure["keys"]),
            number(&exposure["holds"]),
            number(&exposure["blanks"])
        )
    } else {
        "此日志未记录曝光统计".to_owned()
    };
    let drawings = items(&layer["drawings"]);
    let name = |index: usize, value: &Value| {
        value
            .as_str()
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("未命名 #{}", index + 1), str::to_owned)
    };
    let mut info = view()
        .gap_2()
        .px_3()
        .pb_3()
        .child(text(summary).text_sm().font_weight(FontWeight::MEDIUM))
        .child(caption(metadata.to_owned()));
    if let Some(i) = layer["thumbnail_drawing"].as_u64().map(|v| v as usize) {
        if let Some(drawing) = drawings.get(i) {
            info = info.child(caption(format!(
                "预览：{}（首张非空动画纸）",
                name(i, drawing)
            )));
        }
    }
    if !drawings.is_empty() {
        let labels = drawings
            .iter()
            .enumerate()
            .map(|(i, v)| name(i, v))
            .collect::<Vec<_>>();
        info = info.child(text(format!("动画纸：{}", labels.join(" / "))).text_sm());
    }
    info
}

fn layer_row(
    layer: &Value,
    index: usize,
    metadata: &str,
    selected: Signal<Option<usize>>,
) -> AnyElement {
    let name = layer_name(layer);
    let group = names(&layer["group"]);
    let tile = preview(layer);
    let mut thumb = view()
        .w(px(52.))
        .h(px(52.))
        .rounded(px(7.))
        .overflow_hidden()
        .items_center()
        .justify_center()
        .bg(move || theme().muted);
    thumb = if let Some(src) = tile {
        thumb.child(image(src).w(px(52.)).h(px(52.)))
    } else {
        thumb.child(
            caption(
                if layer["exposure"].is_object() && items(&layer["drawings"]).is_empty() {
                    "空层"
                } else {
                    "无预览"
                },
            )
            .text_xs(),
        )
    };
    let mut label = view().gap_1().min_w(px(0.)).flex_1().child(
        text(format!("{}   {name}", index + 1))
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD),
    );
    if !group.is_empty() {
        label = label.child(caption(group));
    }
    let label = label.child(caption(layer_state(layer)));
    let active = move || selected.get() == Some(index);
    let header = button()
        .flex_row()
        .items_center()
        .gap_3()
        .p_3()
        .rounded(px(10.))
        .hover(|s| s.bg(SUBTLE))
        .focus_visible(|s| s.outline(px(2.)).outline_color(ACCENT))
        .on_press(move || {
            selected.update(|old| {
                *old = if *old == Some(index) {
                    None
                } else {
                    Some(index)
                }
            })
        })
        .child(thumb)
        .child(label)
        .child(
            text(move || if active() { "收起" } else { "详情" })
                .text_sm()
                .text_color(ACCENT),
        );
    let info = layer_info(layer, metadata);
    view()
        .gap_1()
        .rounded(px(10.))
        .bg(move || {
            if active() {
                SUBTLE
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .child(header)
        .child(when(active, move || info.clone()))
        .into_element()
}

fn detail(section: &str, item: &Value) -> (String, String) {
    match section {
        "layers" => layer_text(item),
        "markers" => (
            format!("帧 {}", number(&item[0])),
            item[1]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or("无标签")
                .to_owned(),
        ),
        "camera" => (
            format!("帧 {}", number(&item["frame"])),
            format!(
                "位置 ({}, {})   ·   旋转 {}°   ·   缩放 {}",
                number(&item["x"]),
                number(&item["y"]),
                number(&item["rotation"]),
                number(&item["zoom"])
            ),
        ),
        _ => (
            item["track"].as_str().unwrap_or("音频引用").into(),
            item.as_object().map_or_else(
                || item.to_string(),
                |obj| {
                    obj.iter()
                        .filter(|(key, _)| key.as_str() != "track")
                        .map(|(k, v)| {
                            format!(
                                "{k}: {}",
                                v.as_str().map_or_else(|| v.to_string(), str::to_owned)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("   ·   ")
                },
            ),
        ),
    }
}

fn details(report: Arc<Report>, key: &'static str) -> impl IntoElement {
    let query = signal(String::new());
    let page = signal(0usize);
    let selected = signal(None::<usize>);
    let entries: Vec<_> = items(&report.data[key])
        .iter()
        .map(|v| detail(key, v))
        .collect();
    let searchable: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(index, (title, body))| {
            let mut line = format!("{title}\n{body}");
            if key == "layers" {
                let layer = &report.data[key][index];
                line.push_str(&layer_state(layer));
                line.push_str(&names(&layer["drawings"]));
            }
            line.to_lowercase()
        })
        .collect();
    let rows = computed(move || {
        let term = query.get().trim().to_lowercase();
        searchable
            .iter()
            .enumerate()
            .filter_map(|(index, line)| line.contains(&term).then_some(index))
            .collect::<Vec<_>>()
    });
    let controls = row()
        .child(
            input()
                .placeholder("搜索名称或属性")
                .on_change(move |s: &str| {
                    selected.set(None);
                    page.set(0);
                    query.set(s.into());
                })
                .min_w(px(140.))
                .flex_1()
                .h(px(36.))
                .px_3()
                .text_sm()
                .bg(move || theme().muted)
                .rounded(px(8.)),
        )
        .child(
            row()
                .gap_2()
                .child(caption(move || {
                    rows.with(|rows| {
                        format!(
                            "{} 条   ·   {} / {}",
                            rows.len(),
                            page.get() + 1,
                            rows.len().div_ceil(PAGE).max(1)
                        )
                    })
                }))
                .child(action(
                    "上一页",
                    false,
                    move || page.get() == 0,
                    move || page.update(|i| *i = i.saturating_sub(1)),
                ))
                .child(action(
                    "下一页",
                    false,
                    move || (page.get() + 1) * PAGE >= rows.with(Vec::len),
                    move || page.update(|i| *i += 1),
                )),
        );
    view().gap_3().child(controls).child(dynamic(move || {
        rows.with(|rows| {
            if rows.is_empty() {
                return vec![caption("没有匹配的记录").into_element()];
            }
            rows.iter()
                .skip(page.get() * PAGE)
                .take(PAGE)
                .map(|&index| {
                    let (title, body) = &entries[index];
                    if key == "layers" {
                        return layer_row(&report.data[key][index], index, body, selected);
                    }
                    view()
                        .gap_1()
                        .pt_3()
                        .border_t_1()
                        .border_color(move || theme().border)
                        .child(
                            text(format!("第 {} 条    {title}", index + 1))
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM),
                        )
                        .child(caption(body.clone()))
                        .into_element()
                })
                .collect()
        })
    }))
}

fn metric(label: &'static str, value: String) -> View {
    view()
        .gap_1()
        .min_w(px(90.))
        .flex_1()
        .child(caption(label))
        .child(title(value))
}

pub(super) fn report_view(ui: Screen, report: Arc<Report>) -> impl IntoElement {
    let d = &report.data;
    let path = report.path.clone();
    let frames = number(&d["frames"]);
    let verified = number(&d["verification"]["frames"]);
    let mut description = Vec::new();
    if let Some(name) = d["name"].as_str().filter(|v| !v.is_empty()) {
        description.push(name.to_string());
    }
    if let Some(w) = d["width"].as_u64() {
        description.push(format!("{w} × {} px", number(&d["height"])));
    }
    description.push(format!("{} DPI", number(&d["dpi"])));
    if let Some(bytes) = d["output_bytes"].as_u64() {
        description.push(format!("{:.1} MB", bytes as f64 / 1_000_000.));
    }
    let mut summary = panel().child(
        row()
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.))
                    .gap_1()
                    .child(title(filename(&path)).number_of_lines(2))
                    .child(caption(description.join("   ·   "))),
            )
            .child(action(
                "在 Finder 中显示",
                false,
                move || ui.busy.get(),
                move || ui.reveal(path.clone()),
            )),
    );
    if d["clip_compatibility"] == true {
        summary = summary.child(caption("兼容模式：相机和标记只保存在日志中。"));
    }
    if report.saved {
        summary = summary
            .child(
                row()
                    .justify_between()
                    .child(
                        text("已保存工程")
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(GOOD),
                    )
                    .child(text("100%").text_sm().text_color(GOOD)),
            )
            .child(bar(|| 100.));
    }
    let drawings: usize = items(&d["layers"])
        .iter()
        .map(|l| items(&l["drawings"]).len())
        .sum();
    summary = summary
        .child(
            row()
                .child(metric("图层", items(&d["layers"]).len().to_string()))
                .child(metric("动画纸", drawings.to_string()))
                .child(metric("帧数", frames))
                .child(metric("帧率", format!("{} fps", number(&d["fps"])))),
        )
        .child(
            view()
                .p_3()
                .gap_1()
                .bg(SUBTLE)
                .rounded(px(9.))
                .child(
                    text(format!(
                        "回读校验   ·   已检查 {verified} 帧的图层像素和曝光"
                    ))
                    .text_sm()
                    .text_color(ACCENT),
                )
                .child(caption(
                    "仅限内部回读，未验证原厂软件能否打开。下方帧号从 0 开始。",
                )),
        );
    let onion = match items(&d["onion"]) {
        [a, b] => format!("前 {a} / 后 {b}"),
        _ => "未记录".into(),
    };
    summary = summary.child(caption(format!(
        "源工程当前帧 {}   ·   洋葱皮 {onion}   ·   ICC {} 字节",
        number(&d["current"]),
        number(&d["icc_bytes"])
    )));
    let section = signal("layers");
    let tabs = row().gap_2().children(
        [
            ("layers", "图层"),
            ("markers", "标记"),
            ("camera", "相机"),
            ("audio_references", "音频引用"),
        ]
        .map(|(key, name)| {
            let n = items(&d[key]).len();
            button()
                .disabled(n == 0)
                .px_3()
                .h_8()
                .rounded(px(8.))
                .justify_center()
                .on_press(move || section.set(key))
                .bg(move || {
                    if section.get() == key {
                        SUBTLE
                    } else {
                        AdaptiveColor::TRANSPARENT
                    }
                })
                .hover(|s| s.bg(SUBTLE))
                .disabled_style(|s| s.opacity(0.52))
                .child(
                    text(format!("{name}  {n}"))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if section.get() == key {
                                ACCENT
                            } else {
                                theme().muted_foreground
                            }
                        }),
                )
        }),
    );
    view().gap_4().child(summary).child(
        panel()
            .child(tabs)
            .child(dynamic(move || details(report.clone(), section.get()))),
    )
}
