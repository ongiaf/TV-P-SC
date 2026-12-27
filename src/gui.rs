//! NSH window. Only the UI thread touches signals; codecs run on the blocking pool.
use crate::{
    detect_kind, parse_container, preflight, save_with_progress, ClipMode, Direction, FileKind,
    Preflight, Update,
};
use nsh_base::{button, input, progress, theme};
use nsh_core::{element::ImageSrc, prelude::*};
#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(windows)]
use nsh_platform_windows as platform;
use serde_json::Value;
use std::{
    fs,
    future::Future,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, Mutex},
    time::Duration,
};

const ACCENT: AdaptiveColor = AdaptiveColor::rgb(0x5144b9, 0xa99cff);
const ON_ACCENT: AdaptiveColor = AdaptiveColor::rgb(0xffffff, 0x191337);
const SUBTLE: AdaptiveColor = AdaptiveColor::rgb(0xf0effb, 0x302b48);
const GOOD: AdaptiveColor = AdaptiveColor::rgb(0x166c52, 0x7ee1ba);

pub fn run_gui() -> ExitCode {
    let code = platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<App>()),
        platform::AppOptions {
            title: "TV[P]SC".into(),
            app_id: "app.tvpsc.desktop".into(),
            ..Default::default()
        },
    );
    #[cfg(target_os = "linux")]
    let code = ExitCode::from(code.get());
    code
}

#[derive(Clone, PartialEq)]
struct Project {
    path: PathBuf,
    size: usize,
    direction: Direction,
    restoring: bool,
    preflight: Preflight,
}

fn filename(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn project_filter() -> FileFilter {
    FileFilter::new("绘画工程与归档", ["tvpp", "clip", "ptxfer"])
}

fn dropped_project(event: &FileDropEvent) -> Result<PathBuf, &'static str> {
    if !event.links.is_empty() || !event.files.is_empty() || event.uris.is_empty() {
        return Err("请拖入本地工程文件。");
    }
    let [uri] = event.uris.as_slice() else {
        return Err("一次只能打开一个工程，请只拖入一个文件。");
    };
    let path = url::Url::parse(uri)
        .ok()
        .filter(|url| url.scheme() == "file" && url.host_str().is_none())
        .and_then(|url| url.to_file_path().ok())
        .ok_or("无法识别本地文件路径。")?;
    if !project_filter().matches(&path) {
        return Err("请拖入 .tvpp、.clip 或 .ptxfer 文件。");
    }
    Ok(path)
}

impl Project {
    fn read(path: PathBuf, bytes: &[u8]) -> Result<Self, String> {
        let package = parse_container(bytes).map_err(|e| e.to_string())?;
        let kind = package
            .as_ref()
            .map_or_else(|| detect_kind(bytes), |p| p.target);
        let direction = match kind {
            FileKind::Tvp => Direction::TvpToCsp,
            FileKind::Csp => Direction::CspToTvp,
            FileKind::Unknown => {
                return Err("无法识别文件，请选择 TVPP、CLIP 或 PTXFER 文件。".into())
            }
        };
        if let Some(p) = &package {
            if p.source != direction.target() || detect_kind(&p.payload) != p.source {
                return Err("归档中的工程格式与记录不符。".into());
            }
        }
        let preflight = preflight(bytes)?;
        Ok(Self {
            path,
            size: bytes.len(),
            direction,
            restoring: package.is_some(),
            preflight,
        })
    }

    fn description(&self) -> String {
        let route = match (self.restoring, self.direction) {
            (true, _) => "PTXFER  →  还原原工程",
            (_, Direction::TvpToCsp) => "TVPaint  →  CLIP STUDIO PAINT",
            (_, Direction::CspToTvp) => "CLIP STUDIO PAINT  →  TVPaint",
        };
        format!("{route}   ·   {:.1} MB", self.size as f64 / 1_000_000.)
    }

    fn save(
        self,
        output: &Path,
        index: usize,
        mode: ClipMode,
        notify: impl Fn(Update),
    ) -> Result<Option<Value>, String> {
        let bytes = fs::read(&self.path).map_err(|e| e.to_string())?;
        if Self::read(self.path.clone(), &bytes)? != self {
            return Err("源文件已更改，请重新选择。".into());
        }
        save_with_progress(&bytes, output, self.direction, index, mode, &notify)
            .map(|(_, report)| report)
            .map_err(|e| e.to_string())
    }
}

#[derive(PartialEq)]
struct Report {
    path: PathBuf,
    data: Value,
    saved: bool,
}

impl Report {
    fn load(path: PathBuf) -> Result<Self, String> {
        let data: Value = serde_json::from_reader(std::io::BufReader::new(
            fs::File::open(&path).map_err(|e| e.to_string())?,
        ))
        .map_err(|e| format!("无法解析日志：{e}"))?;
        if !data["layers"].is_array()
            || !data["frames"].is_u64()
            || !data["fps"].is_number()
            || !data["verification"]["frames"].is_u64()
        {
            return Err("请选择 TV[P]SC 生成的 .transfer.json 日志。".into());
        }
        Ok(Self {
            path,
            data,
            saved: false,
        })
    }
}

enum Source {
    Project(Project),
    Report(Report),
}

#[derive(Clone, Copy)]
struct Screen {
    owner: Owner,
    project: Signal<Option<Project>>,
    busy: Signal<bool>,
    dragging: Signal<bool>,
    selected_part: Signal<usize>,
    output_name: Signal<String>,
    compatible: Signal<bool>,
    error: Signal<String>,
    update: Signal<Option<Update>>,
    report: Signal<Option<Arc<Report>>>,
    restored: Signal<Option<PathBuf>>,
}

impl Screen {
    // The initiating button can disappear during a transition. Keep the job
    // owned by the window rather than the conditional button subtree.
    fn start(self, job: impl Future<Output = Result<(), String>> + 'static) {
        if self.busy.get_untracked() {
            return;
        }
        self.dragging.set(false);
        self.busy.set(true);
        self.error.set(String::new());
        self.owner.run(|| {
            spawn(async move {
                let result = job.await;
                batch(|| {
                    self.update.set(None);
                    self.busy.set(false);
                    if let Err(e) = result {
                        self.error.set(e);
                    }
                });
            });
        });
    }

    fn reveal(self, path: PathBuf) {
        self.owner.run(|| {
            spawn(async move {
                if let Err(e) = reveal_path(path).await {
                    self.error.set(e);
                }
            });
        });
    }

    fn accepts_project(self) -> bool {
        !self.busy.get_untracked()
            && self.report.get_untracked().is_none()
            && self.restored.get_untracked().is_none()
    }

    fn drop_project(self, event: &FileDropEvent) {
        self.dragging.set(false);
        if !self.accepts_project() {
            return;
        }
        match dropped_project(event) {
            Ok(path) => self.start(self.load(path)),
            Err(message) => self.error.set(message.into()),
        }
    }

    async fn choose(self, log: bool) -> Result<(), String> {
        let filter = if log {
            FileFilter::new("转换日志 (.transfer.json)", ["json"])
        } else {
            project_filter()
        };
        if let Some(path) = file_dialog().filter(filter).open_file().await? {
            self.load(path).await?;
        }
        Ok(())
    }

    async fn load(self, path: PathBuf) -> Result<(), String> {
        let log = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        self.update.set(Some(Update {
            stage: if log {
                "读取转换日志"
            } else {
                "检查工程与时间轴"
            },
            percent: 0,
            layers: None,
        }));
        let source = blocking(move || {
            if log {
                return Report::load(path).map(Source::Report);
            }
            if !fs::metadata(&path).map_err(|e| e.to_string())?.is_file() {
                return Err("请选择工程文件，而不是文件夹。".into());
            }
            let bytes = fs::read(&path).map_err(|e| e.to_string())?;
            Project::read(path, &bytes).map(Source::Project)
        })
        .await
        .map_err(|e| e.to_string())??;
        self.restored.set(None);
        match source {
            Source::Project(p) => {
                self.report.set(None);
                self.selected_part.set(0);
                self.output_name.set(String::new());
                self.compatible.set(false);
                self.project.set(Some(p));
            }
            Source::Report(r) => self.report.set(Some(Arc::new(r))),
        }
        Ok(())
    }

    async fn save(self, project: Project) -> Result<(), String> {
        let index = self.selected_part.get_untracked();
        let mode = if self.compatible.get_untracked() {
            ClipMode::Compatible
        } else {
            ClipMode::Full
        };
        let name = output_filename(&project, index, &self.output_name.get_untracked(), mode)?;
        let Some(folder) = file_dialog()
            .title(format!("保存 {name} 到文件夹"))
            .button_label("转换并保存")
            .open_folder()
            .await?
        else {
            return Ok(());
        };
        let output = folder.join(name);
        self.update.set(Some(Update {
            stage: if project.restoring {
                "还原原工程"
            } else {
                "检查源文件"
            },
            percent: 1,
            layers: None,
        }));
        // Bound pending UI work to one snapshot even for thousands of chunks.
        let pending = Arc::new(Mutex::new(None));
        let latest = pending.clone();
        let pump = set_interval(Duration::from_millis(80), move || {
            if let Some(update) = latest.lock().unwrap().take() {
                self.update.set(Some(update));
            }
        });
        let job = blocking(move || {
            let data =
                project.save(&output, index, mode, |u| *pending.lock().unwrap() = Some(u))?;
            Ok::<_, String>((output, data))
        })
        .await;
        pump.cancel();
        let (path, data) = job.map_err(|e| e.to_string())??;
        match data {
            Some(data) => self.report.set(Some(Arc::new(Report {
                path,
                data,
                saved: true,
            }))),
            None => self.restored.set(Some(path)),
        }
        Ok(())
    }
}

fn action(
    label: impl IntoReactive<SharedString>,
    primary: bool,
    disabled: impl Fn() -> bool + 'static,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .disabled(disabled)
        .on_press(press)
        .h(px(36.))
        .px_4()
        .rounded(px(9.))
        .items_center()
        .justify_center()
        .bg(move || if primary { ACCENT } else { theme().secondary })
        .hover(|s| s.opacity(0.86))
        .active(|s| s.opacity(0.7))
        .focus_visible(|s| s.outline(px(2.)).outline_color(ACCENT))
        .disabled_style(|s| s.opacity(0.45))
        .child(
            text(label)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if primary {
                        ON_ACCENT
                    } else {
                        theme().secondary_foreground
                    }
                }),
        )
}

fn caption(label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .text_size(px(13.))
        .text_color(move || theme().muted_foreground)
}

fn title(label: impl IntoReactive<SharedString>) -> Text {
    text(label).text_lg().font_weight(FontWeight::SEMIBOLD)
}

fn panel() -> View {
    view()
        .gap_3()
        .p_5()
        .rounded(px(15.))
        .bg(move || theme().card)
}
fn row() -> View {
    view().flex_row().gap_3().items_center().flex_wrap()
}

fn bar(value: impl Fn() -> f32 + 'static) -> impl IntoElement {
    progress()
        .value(value)
        .track_style(|s| {
            s.h(px(8.))
                .rounded(px(4.))
                .overflow_hidden()
                .bg(ACCENT.opacity(0.16))
        })
        .indicator_style(|s| s.h(px(8.)).rounded(px(4.)).bg(ACCENT))
        .accessibility_label("转换进度")
}

fn transfer_progress(ui: Screen) -> impl IntoElement {
    panel()
        .gap_4()
        .child(
            row()
                .justify_between()
                .child(title(move || ui.update.get().map_or("", |u| u.stage)))
                .child(
                    text(move || {
                        ui.update
                            .get()
                            .filter(|u| u.percent > 0)
                            .map_or(String::new(), |u| format!("{}%", u.percent))
                    })
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ACCENT),
                ),
        )
        .child(when(
            move || ui.update.get().is_some_and(|u| u.percent > 0),
            move || bar(move || ui.update.get().map_or(0., |u| u.percent as f32)),
        ))
        .child(caption(move || {
            ui.update.get().and_then(|u| u.layers).map_or_else(
                || "请保持窗口打开，原文件不会被覆盖。".into(),
                |(done, total)| format!("已写入 {done} / {total} 层"),
            )
        }))
}

fn select_button(ui: Screen, empty: bool) -> impl IntoElement {
    action(
        if empty {
            "选择工程…"
        } else {
            "更换工程…"
        },
        empty,
        move || ui.busy.get(),
        move || ui.start(ui.choose(false)),
    )
}

fn import_panel(ui: Screen) -> View {
    panel()
        .border_2()
        .border_color(move || {
            if ui.dragging.get() {
                ACCENT
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .bg(move || {
            if ui.dragging.get() {
                SUBTLE
            } else {
                theme().card
            }
        })
}

fn welcome(ui: Screen) -> impl IntoElement {
    let mut content = import_panel(ui).items_center().gap_4().py_8();
    if let Ok(image_data) = csp_format::RgbaImage::from_png(include_bytes!("../icons/tvpsc.png")) {
        let small = image_data.resize_area(176, 176);
        content = content.child(
            image(ImageSrc::rgba(176, 176, small.pixels))
                .w(px(88.))
                .h(px(88.)),
        );
    }
    content
        .child(
            text("TVPaint  ⇄  CLIP STUDIO PAINT")
                .text_2xl()
                .text_center()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            title(move || {
                if ui.dragging.get() {
                    "松开以打开工程"
                } else {
                    "将工程文件拖到此处"
                }
            })
            .text_center(),
        )
        .child(select_button(ui, true))
        .child(caption("支持 .tvpp、.clip，也可还原 .ptxfer 归档").text_center())
}

fn output_filename(
    p: &Project,
    index: usize,
    custom: &str,
    mode: ClipMode,
) -> Result<String, String> {
    let ext = p.direction.extension();
    let custom = custom.trim();
    let mut stem = if custom.is_empty() {
        let mut name = p
            .path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if p.preflight.parts.len() > 1 {
            name.push_str(&format!("-{:03}", index + 1));
        }
        if mode == ClipMode::Compatible {
            name.push_str("-compat");
        }
        name
    } else {
        custom.to_owned()
    };
    if stem.contains(['/', '\\', ':', '\0']) || stem.starts_with('.') || stem.is_empty() {
        return Err("请输入文件名，不要包含路径或以点开头。".into());
    }
    if !Path::new(&stem)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
    {
        stem.push('.');
        stem.push_str(ext);
    }
    Ok(stem)
}

fn ready(ui: Screen, p: Project) -> impl IntoElement {
    let count = p.preflight.parts.len();
    let mut parts = row().child(
        text(move || {
            ui.project.with(|project| {
                project
                    .as_ref()
                    .and_then(|p| p.preflight.parts.get(ui.selected_part.get()))
                    .cloned()
                    .unwrap_or_default()
            })
        })
        .flex_1()
        .min_w(px(0.))
        .text_sm(),
    );
    if count > 1 {
        parts = parts
            .child(caption(move || {
                format!("{} / {count}", ui.selected_part.get() + 1)
            }))
            .child(action(
                "上一个",
                false,
                move || ui.busy.get() || ui.selected_part.get() == 0,
                move || ui.selected_part.update(|i| *i -= 1),
            ))
            .child(action(
                "下一个",
                false,
                move || ui.busy.get() || ui.selected_part.get() + 1 >= count,
                move || ui.selected_part.update(|i| *i += 1),
            ));
    }
    let warnings = p.preflight.warnings.iter().map(|w| {
        view()
            .flex_row()
            .gap_2()
            .child(text("•").text_color(ACCENT))
            .child(caption(w.clone()).flex_1().min_w(px(0.)))
    });
    let source = import_panel(ui)
        .child(when(
            move || ui.dragging.get(),
            || title("松开以更换工程").text_color(ACCENT),
        ))
        .child(
            row()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .gap_1()
                        .child(title(filename(&p.path)).number_of_lines(2))
                        .child(caption(p.description())),
                )
                .child(select_button(ui, false)),
        )
        .child(view().h(px(1.)).bg(move || theme().border))
        .child(parts);
    let check = panel().child(title("转换前检查")).children(warnings);
    let mut options = panel();
    if p.direction == Direction::TvpToCsp && !p.restoring {
        options = options.child(
            row()
                .child(action(
                    move || {
                        if ui.compatible.get() {
                            "切换为完整模式"
                        } else {
                            "切换为兼容模式"
                        }
                    },
                    false,
                    move || ui.busy.get(),
                    move || ui.compatible.update(|b| *b = !*b),
                ))
                .child(
                    caption(move || {
                        if ui.compatible.get() {
                            "兼容模式：保留分层和曝光，相机和标记只存入日志。"
                        } else {
                            "完整模式：写入相机和标记。CSP 无法打开时可试兼容模式。"
                        }
                    })
                    .flex_1()
                    .min_w(px(190.)),
                ),
        );
    }
    let suggested = p.clone();
    let options = options
        .child(
            row()
                .child(caption("文件名"))
                .child(
                    input()
                        .value(move || ui.output_name.get())
                        .placeholder(move || {
                            output_filename(
                                &suggested,
                                ui.selected_part.get(),
                                "",
                                if ui.compatible.get() {
                                    ClipMode::Compatible
                                } else {
                                    ClipMode::Full
                                },
                            )
                            .unwrap_or_default()
                        })
                        .on_change(move |s: &str| ui.output_name.set(s.into()))
                        .min_w(px(130.))
                        .flex_1()
                        .h(px(36.))
                        .px_3()
                        .text_sm()
                        .bg(move || theme().muted)
                        .rounded(px(8.)),
                )
                .child(action(
                    "选择保存文件夹…",
                    true,
                    move || ui.busy.get(),
                    move || ui.start(ui.save(p.clone())),
                )),
        )
        .child(caption("写入并核对后才会显示工程文件，不覆盖同名文件。"));
    view().gap_4().child(source).child(check).child(options)
}

fn workspace(ui: Screen) -> AnyElement {
    if let Some(report) = ui.report.get() {
        return report_view(ui, report).into_element();
    }
    if let Some(path) = ui.restored.get() {
        return panel()
            .child(title("已还原原工程"))
            .child(caption(filename(&path)))
            .child(
                row()
                    .child(action(
                        "在文件夹中显示",
                        true,
                        || false,
                        move || ui.reveal(path.clone()),
                    ))
                    .child(select_button(ui, false)),
            )
            .into_element();
    }
    match ui.project.get() {
        Some(p) => ready(ui, p).into_element(),
        None => welcome(ui).into_element(),
    }
}

#[component]
pub fn App() -> impl IntoElement {
    nsh_core::element::desktop::set_quit_mode(nsh_core::desktop::QuitMode::LastWindowClosed);
    nsh_core::element::desktop::window()
        .id("main")
        .title("TV[P]SC")
        .default_size(size(px(800.), px(760.)))
        .content(transfer_screen)
}

fn transfer_screen() -> impl IntoElement {
    let ui = Screen {
        owner: Owner::current(),
        project: signal(None),
        busy: signal(false),
        dragging: signal(false),
        error: signal(String::new()),
        update: signal(None),
        selected_part: signal(0),
        output_name: signal(String::new()),
        compatible: signal(false),
        report: signal(None),
        restored: signal(None),
    };
    if let Some(path) = std::env::args_os()
        .nth(2)
        .filter(|_| std::env::args_os().nth(1).is_some_and(|a| a == "gui"))
    {
        ui.start(ui.load(path.into()));
    }
    let header = row()
        .justify_between()
        .child(title(move || {
            if ui.report.with(Option::is_some) {
                "转换日志"
            } else {
                "工程转换"
            }
        }))
        .child(
            row()
                .child(when(
                    move || ui.report.with(Option::is_some),
                    move || {
                        action(
                            "返回转换",
                            false,
                            move || ui.busy.get(),
                            move || {
                                ui.report.set(None);
                                ui.error.set(String::new());
                            },
                        )
                    },
                ))
                .child(action(
                    "打开日志…",
                    false,
                    move || ui.busy.get(),
                    move || ui.start(ui.choose(true)),
                )),
        );
    view()
        .flex_1()
        .on_file_drag_enter(move || ui.dragging.set(ui.accepts_project()))
        .on_file_drag_leave(move || ui.dragging.set(false))
        .on_file_drop(move |event: &FileDropEvent| ui.drop_project(event))
        .bg(AdaptiveColor::rgb(0xf5f5fa, 0x17171e))
        .text_color(move || theme().foreground)
        .child(
            view()
                .w_full()
                .max_w(px(920.))
                .self_center()
                .px_6()
                .py_4()
                .child(header),
        )
        .child(when(
            move || ui.error.with(|v| !v.is_empty()),
            move || {
                text(move || ui.error.get())
                    .text_sm()
                    .text_color(move || theme().destructive)
                    .px_6()
                    .pb_3()
            },
        ))
        .child(
            when(
                move || ui.update.with(Option::is_some),
                move || {
                    view()
                        .self_center()
                        .w_full()
                        .max_w(px(920.))
                        .px_6()
                        .gap_4()
                        .child(transfer_progress(ui))
                        .child(when(
                            move || ui.project.with(Option::is_some),
                            move || {
                                caption(move || {
                                    ui.project.with(|p| {
                                        p.as_ref().map(|p| filename(&p.path)).unwrap_or_default()
                                    })
                                })
                            },
                        ))
                },
            )
            .otherwise(move || {
                scroll().flex_1().child(
                    view()
                        .self_center()
                        .w_full()
                        .max_w(px(920.))
                        .px_6()
                        .pb_6()
                        .child(dynamic(move || workspace(ui))),
                )
            }),
        )
}

mod report;
use report::report_view;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finder_decodes_local_names_once_and_rejects_ambiguous_drops() {
        let mut event = FileDropEvent::default();
        let base = if cfg!(windows) { "C:/tmp" } else { "/tmp" };
        let path = Path::new(base).join("动画 %20#.CLIP");
        let second = Path::new(base).join("second.tvpp");
        event
            .uris
            .push(url::Url::from_file_path(&path).unwrap().into());
        assert_eq!(dropped_project(&event).unwrap(), path);
        event
            .uris
            .push(url::Url::from_file_path(&second).unwrap().into());
        assert!(dropped_project(&event).is_err());
        event.uris.remove(0);
        assert_eq!(dropped_project(&event).unwrap(), second);
        for uri in [
            "https://example.com/remote.clip",
            "file://remote/tmp/a.clip",
            "file:///tmp/a.jpg",
        ] {
            event.uris[0] = uri.into();
            assert!(dropped_project(&event).is_err());
        }
    }
}
