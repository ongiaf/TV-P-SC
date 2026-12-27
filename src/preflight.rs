use crate::{detect_kind, parse_container, tvpp_read, FileKind};
use csp_format::{animation::TrackKind, ClipFile, LayerKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preflight {
    pub parts: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn preflight(bytes: &[u8]) -> Result<Preflight, String> {
    let mut warnings = Vec::new();
    if parse_container(bytes).map_err(|e| e.to_string())?.is_some() {
        return Ok(Preflight {
            parts: vec!["原工程".into()],
            warnings: vec!["旧版 PTXFER：仅还原原始文件".into()],
        });
    }
    let parts = match detect_kind(bytes) {
        FileKind::Unknown => return Err("需要 TVPaint 11 或 CLIP 工程".into()),
        FileKind::Tvp => {
            let parts = tvpp_read::clips(bytes)?;
            warnings.push("CLIP 动画导出仍在测试。请保留原工程，用 CSP 打开并核对时间轴。".into());
            warnings.push(
                "仅转换画布内的 8 位动画；循环、往返与保持按曝光展开，混合模式可能近似".into(),
            );
            warnings.push("颜色分组只设置图层面板色，不创建分组文件夹。组名保存在日志中。".into());
            warnings.push("完整模式转换相机位置、旋转和缩放，不含运动模糊；声音只记录引用".into());
            if bytes.windows(4).any(|s| s == b"LRSH") {
                warnings.push("检测到 CTG：保留上色结果，不保留构造笔画和关联".into());
            }
            parts
        }
        FileKind::Csp => {
            let file = ClipFile::from_bytes(bytes.to_vec()).map_err(|e| e.to_string())?;
            let mut counts = std::collections::BTreeMap::new();
            for l in &file.layers.layers {
                let mut flag =
                    |message: &'static str| *counts.entry(message).or_insert(0usize) += 1;
                if l.has_mask() {
                    flag("蒙版无法独立编辑");
                }
                if l.clipping {
                    flag("剪贴关系可能改变");
                }
                if l.kind.is_folder() && l.kind != LayerKind::Root {
                    flag("文件夹可能拆为独立动画层");
                }
                if !l.kind.is_folder() && !matches!(l.kind, LayerKind::Raster | LayerKind::Paper) {
                    flag("非栅格内容会栅格化或缺失（含矢量、文字、3D）");
                }
                if l.row.truthy("LayerEffectAttached") || l.row.is_set("LayerEffectInfo") {
                    flag("图层效果可能丢失");
                }
                if !matches!(l.blend, 0 | 30) {
                    flag("特殊混合模式可能近似");
                }
                if l.row.truthy("TimeLineLayerKeyFrameEnabled") {
                    flag("变换关键帧可能转为逐帧图像");
                }
            }
            for (label, n) in counts {
                warnings.push(format!("{label}（{n} 层）"));
            }
            warnings
                .push("TVPP 11 写入为实验功能。仅转画布内 8 位像素，半透明边缘有量化误差".into());
            let mut parts = Vec::new();
            if let Some(anim) = file.animation().map_err(|e| e.to_string())? {
                for t in &anim.timelines {
                    parts.push(format!(
                        "{} · {} fps · {} 帧",
                        t.name, t.frame_rate, t.end_frame
                    ));
                    if t.tracks
                        .iter()
                        .any(|tr| matches!(tr.kind, TrackKind::Camera))
                    {
                        warnings.push(format!("{}：相机作用范围、插值可能变化", t.name));
                    }
                    if t.tracks
                        .iter()
                        .any(|tr| matches!(tr.kind, TrackKind::Other(kind) if kind != 1000))
                    {
                        warnings.push(format!("{}：存在未映射的轨道，声音与特效可能缺失", t.name));
                    }
                }
            }
            if parts.is_empty() {
                parts.push("静态画布".into());
            }
            parts
        }
    };
    if parts.is_empty() {
        return Err("未找到可转换的剪辑".into());
    }
    if parts.len() > 1 {
        warnings.push("每次只导出所选部分；命令行 --all 可分别导出全部".into());
    }
    warnings.push(
        "不转换历史、外部素材或工作区。标记、洋葱皮、色彩配置及声音信息可能只保留在伴随文件。"
            .into(),
    );
    Ok(Preflight { parts, warnings })
}
