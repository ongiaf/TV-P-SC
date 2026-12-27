use std::env;
use std::process::ExitCode;
use tvpsc::{format_inspect, inspect_file, preflight, save_part_with_mode, ClipMode, Direction};

fn usage() -> &'static str {
    "TV[P]SC
Usage:
  tvpsc gui [project | report.transfer.json]
  tvpsc tvp-to-csp <input.tvpp> <new.clip> [--part N | --all] [--compat]
  tvpsc csp-to-tvp <input.clip> <new.tvpp> [--part N | --all]
  tvpsc preflight <input>
  tvpsc inspect <input>

Transfers raster layers, cel exposures and frame rate. CLIP animation and TVPaint 11 writing are experimental.
Parts are numbered from 1. --all writes separate numbered projects. Existing files are not replaced.
--compat keeps layers and exposures; camera and labels are saved only to .transfer.json.
For old PTXFER files, use the inverse command to restore the original project.
"
}

fn run(args: &[String]) -> Result<(), String> {
    match args.get(1).map(String::as_str) {
        Some(command @ ("tvp-to-csp" | "csp-to-tvp" | "preflight")) => {
            let bytes = std::fs::read(args.get(2).ok_or_else(|| usage().to_owned())?)
                .map_err(|e| e.to_string())?;
            let check = preflight(&bytes)?;
            for (index, name) in check.parts.iter().enumerate() {
                eprintln!("{}: {name}", index + 1);
            }
            for warning in &check.warnings {
                eprintln!("注意：{warning}");
            }
            if command == "preflight" {
                return Ok(());
            }
            let direction = if command == "tvp-to-csp" {
                Direction::TvpToCsp
            } else {
                Direction::CspToTvp
            };
            let path = std::path::Path::new(args.get(3).ok_or_else(|| usage().to_owned())?);
            let count = check.parts.len();
            let (flags, mode) = match &args[4..] {
                [flags @ .., last] if last == "--compat" && direction == Direction::TvpToCsp => {
                    eprintln!("兼容模式：保留分层和曝光，相机和标记只存入日志。");
                    (flags, ClipMode::Compatible)
                }
                flags => (flags, ClipMode::Full),
            };
            let indices = match flags {
                [] if count == 1 => 0..1,
                [flag] if flag == "--all" => 0..count,
                [flag, number] if flag == "--part" => {
                    let n = number
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=count).contains(n))
                        .ok_or("Invalid part number")?;
                    n - 1..n
                }
                _ => return Err("Select --part N or --all".into()),
            };
            for i in indices {
                let dest = if args.get(4).is_some_and(|s| s == "--all") {
                    let stem = path
                        .file_stem()
                        .ok_or("Missing file name")?
                        .to_string_lossy();
                    let ext = path
                        .extension()
                        .ok_or("Missing extension")?
                        .to_string_lossy();
                    path.with_file_name(format!("{stem}-{:03}.{ext}", i + 1))
                } else {
                    path.to_owned()
                };
                let summary = save_part_with_mode(&bytes, &dest, direction, i, mode)
                    .map_err(|e| e.to_string())?;
                println!("{}: {summary}", dest.display());
            }
            Ok(())
        }
        Some("inspect") => {
            let path = args.get(2).ok_or_else(|| usage().to_owned())?;
            let info = inspect_file(path).map_err(|e| e.to_string())?;
            print!("{}", format_inspect(&info));
            Ok(())
        }
        Some("--help") | Some("-h") => {
            print!("{}", usage());
            Ok(())
        }
        None => Err(usage().to_owned()),
        Some(command) => Err(format!("unknown command '{command}'\n\n{}", usage())),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    if matches!(args.get(1).map(String::as_str), None | Some("gui")) {
        return tvpsc::gui::run_gui();
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(2)
        }
    }
}
