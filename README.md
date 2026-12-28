# TV[P]SC

Convert layered animation projects between TVPaint 11 `.tvpp` and CLIP STUDIO PAINT `.clip`.

**Tested with:** TVPaint Animation 11 Professional (TVP 11 Pro) and CLIP STUDIO PAINT EX 3.0 (CSP EX 3.0).
Other versions may behave differently.

```sh
nix build .
open "result/Applications/TV[P]SC.app"
```

Download the desktop app from [GitHub Releases](https://github.com/ongiaf/TV-P-SC/releases/latest).

- macOS (Apple Silicon): unzip `tvpsc-macos-arm64.zip` and open **TV[P]SC.app**.
- Windows (x64): double-click `tvpsc-gui.exe` or use `tvpsc.exe` for the command line.
  Each runs independently without installing the Visual C++ Redistributable.
- Linux (Ubuntu 24.04 x64): run `sudo apt install ./tvpsc-linux-x64.deb` and launch **TV[P]SC** from the application menu.
  The standalone Linux binary also requires GTK 4.14 or later.

Drag one `.tvpp`, `.clip` or `.ptxfer` file into the import window, or click **选择工程**.
Read **转换前检查**, then select a clip or timeline.
Enter a filename or use the suggested name. Choose **选择保存文件夹** and confirm the folder.
The output appears only after the app writes and checks the complete file. Existing files, including empty files, are never replaced.
If CSP rejects a CLIP, choose **切换为兼容模式**. This keeps layers and exposures but saves camera keys and markers only in the report.
The progress bar tracks import, layer writing, readback, verification and saving.
After conversion, inspect the report in the window. **打开日志** loads an existing `.transfer.json`.
Use `tvpsc gui <path>` to open a project or report on any supported desktop.
The Rust library and command-line tool are both named `tvpsc`.
The app detects the input format and never overwrites existing files.

## Automated builds

Pushing a tag publishes a [GitHub Release](https://github.com/ongiaf/TV-P-SC/releases/latest) after all three builds and tests pass.
Each release includes desktop apps, command-line tools and `SHA256SUMS`.

[GitHub Actions](https://github.com/ongiaf/TV-P-SC/actions/workflows/ci.yml) builds and tests every push and pull request.
Select a successful run and download its artifacts within 14 days:

- `tvpsc-macos-arm64`: Apple Silicon app and bundled CLI.
- `tvpsc-windows-x64`: `tvpsc-gui.exe` and `tvpsc.exe`.
- `tvpsc-linux-x64`: Debian package and a tar archive containing `tvpsc`.

## Command line

```sh
./result/bin/tvpsc tvp-to-csp input.tvpp converted.clip
./result/bin/tvpsc tvp-to-csp input.tvpp converted-compat.clip --compat
./result/bin/tvpsc csp-to-tvp input.clip converted.tvpp
./result/bin/tvpsc inspect input.tvpp
./result/bin/tvpsc preflight input.clip
./result/bin/tvpsc csp-to-tvp input.clip selected.tvpp --part 2
./result/bin/tvpsc tvp-to-csp input.tvpp sequence.clip --all
```

## What transfers

- Parts start at 1. `--all` exports separate numbered files, not one combined project.
- TVPaint → CLIP: animation folders preserve drawing names, holds, blanks and references. Duplicate names get unique suffixes.
- The camera track starts expanded. Hidden layers keep their visibility settings and timeline rows.
- TVPaint color groups set the palette color on each CLIP animation layer without creating group folders. The report retains group names.
- Repeat, ping-pong and hold become exposures within the timeline. Extending the timeline does not extend those cycles.
- TVPaint camera paths become linear CSP camera keys. Speed profiles, crop framing and motion blur can differ.
- CLIP → TVPaint: nested drawings split into tracks. Masks, clipping, local cameras and transforms are baked into pixels where possible.
- TVPaint color groups cannot represent every nested folder. Up to 26 group and color combinations receive labels.
- Colors, opacity and blend modes can differ. CTG uses its calculated fill. Text, vector strokes, 3D and effects may be missing.

Each export checks layer pixels and exposures against the imported tracks at every frame. This does not compare vendor-rendered composites.
Keep the adjacent `.transfer.json` for groups, drawing names, behaviors, markers, onion settings and detected audio references.
Audio files are not copied or mixed. Embedded source profiles, when detected, are saved as `.icc`; no color-space conversion is applied.

TVPP exports open on the current frame, or the first visible drawing if the current frame is blank.
The project preview approximates the visible stack. Export stops if no frame contains visible pixels.

**CLIP animation and TVPP writing are experimental.** Internal readback does not establish that either editor can open the file.
Keep your source and check the exported layers and timeline in the target editor before editing.
The codecs use the [OpenTVP format notes](https://github.com/flablog/opentvp/blob/main/docs/FORMAT.md) and [csp-format](https://docs.rs/csp-format/0.2.1/csp_format/).

## Recover old files

Earlier versions saved PTXFER archives even under project extensions. Select one and choose **还原工程** to recover its original file. Then convert that file.
From the CLI, use the inverse direction to restore an archive. `inspect` identifies archives as `container=compatibility`.
