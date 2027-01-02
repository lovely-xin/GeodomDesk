# 构建与分发

从客户端仓库根目录选择工作流。手动运行只做验证和打包。拉取请求与 `main` 推送按各工作流的路径条件触发，正式发布仅由符合条件的 `main` 推送执行。

| 产品 | 入口 | 手动验证范围 | 发布方式 |
| --- | --- | --- | --- |
| GeodomDesk | [Build GeodomDesk](../.github/workflows/build-client.yml) | 默认 `desktop` 检查 Windows 和 Ubuntu。可选 `windows`、`ubuntu`、`android` 或 `all` | 三个平台均通过后，按基础版本发布。安装包使用 `<版本>-r<构建号>` |
| 独立 CLI | [Build standalone GeodomDesk CLI](../.github/workflows/build-standalone-cli.yml) | 默认 `all`，也可单选 `windows` 或 `ubuntu` | 双平台压缩包和校验文件，标签为 `cli-v<版本>-r<构建号>` |
| GeodomLink | [Build GeodomLink](../.github/workflows/build-link.yml) | 默认 `all`，也可单选 `windows` 或 `ubuntu` | 独立的 Windows、Linux 便携包和对应源码，标签为 `link-v<版本>` |

只改 Markdown 文档不触发主程序或 Link 编译。独立 CLI 变更随包说明、技能时会重打独立包。

桌面主程序与 Link 共用 `shared/windows/`。仅改共享窗口代码或共用的 Windows Flutter 安装脚本时，两个产品只验证 Windows。其他平台选择见 [build_scope.py](release/build_scope.py)。主程序手动验证时可填 `expected_sha` 锁定提交，`desktop` 配合 `validate_android` 等同 `all`。旧参数 `validation_only` 仅为兼容保留。

## 版本与发布文字

- 主程序基础版本位于 `source/Cargo.toml` 和 `source/flutter/pubspec.yaml`。CI 分配 `GEODOMDESK_BUILD_NUMBER` 并记录源码提交。[更新日志](../CHANGELOG.md)使用 `## 版本` 标题，优先匹配带修订号的版本，其次匹配基础版本。正文会显示在安装更新提示中，按纯文本写，最多 120 行、8192 个 UTF-8 字节。
- Windows 和 Ubuntu 安装包附带 CLI。Windows 的 Flutter 打包入口会把本次构建的随包 CLI 复制到运行目录。使用 `--skip-cargo` 时，需提前在 `source/target/release/` 生成同一版本的 `librustdesk.dll` 和 `geodomdesk-cli.exe`。独立版另启用 `embedded-ssh`，发布正文从[独立版更新记录](../docs/standalone-cli-changelog.md)提取当前版本的变更。其包内清单与外部压缩包校验见[独立版说明](../docs/standalone-cli.md)。
- Link 单独维护 Rust 和 Flutter 版本，按基础版本从 `link/CHANGELOG.md` 提取发布正文。构建及随包文档见 [Link 构建说明](https://github.com/lovely-xin/GeodomDesk/blob/main/link/docs/build.md)。

## 候选包与重试

拉取请求和手动任务通过检查后，从对应运行的 Artifacts 下载候选包。Android 候选包使用调试签名，适合在隔离设备上验证，不能覆盖正式安装。三端严格使用 Flutter 锁文件，Android 正式签名前还会执行调试构建和单元测试。推送说明包含 `[cli-only]` 时，主程序只检查桌面端，独立 CLI 仍按自身路径触发。

主程序沿用 `(run_number + 141) × 100 + run_attempt` 分配修订号。上传中断时优先重跑失败作业，复用同一次运行的候选包。工作流只补传缺件，逐项复核大小和 SHA-256。遇到同名异内容或更高主程序修订时停止。三端安装包与源码齐备后，才更新同一标签的 `geodomdesk-build.json`。换包需使用新修订，保留旧版文件。

只有主程序更新仓库的 Latest。独立 CLI 和 Link 已发布的标签均冻结，Link 同版本的其他提交只保留候选包。

### 远控候选包复验

涉及画面或输入的改动，先记录两端实际运行的版本、包摘要、平台、编码、缩放和链路。按[远程桌面性能与诊断](../docs/video-performance.md#回归要点)选取受影响的场景，在相同设备上交替运行基线与候选包。带探针或试验扩展的构建单列。

- 弱网切页时分别计时单人打开新页、第二人加入已打开的页面、两人连接后同时切页。注明两路是否共享带宽。加入耗时从发起连接算起，切页耗时从被控端绘制算起。核对各窗口的页码、上下两处文字和停滚后的末帧。
- 混用新旧版本时交换加入顺序。分别开启被控端和控制端录制，用合成画面检查新人加入、退出后的更新。若录像分段，逐段解码核对交界处和最后一帧。
- 拖动时分开统计被控应用未记录和控制窗口未显示的位置。合屏点击出现偏差时，保留点击前后的源画面和窗口标记，核对拼接处两侧的像素、选点位置及实际落点。

## 本地检查与下载通道

从仓库根目录运行以下命令。完整分发测试需要可用的 Rust 工具链。实际平台构建及安装验证由相应工作流执行。

```sh
PYTHONPATH=distribution python3 -B -m unittest discover -s distribution/tests -v
python3 -B distribution/packaging/verify_rust.py --source source
```

`config/` 提供通道配置和发布模板，`packaging/` 生成安装包与对应源码，`release/` 处理版本、校验和更新。发布工具拒绝预设设备密码。新安装可使用生成的一次性密码，管理员可按设备设置永久密码，升级沿用原设备设置。

云端验证主程序发布文件的来源、大小和 SHA-256，生成 Ed25519 签名更新清单后再切换官网与自动更新入口。签名私钥由部署环境管理。独立 CLI 和 Link 的压缩包校验文件分别随各自版本分发。旧系统 Windows 兼容包由 `legacy_windows` 配置在[官网下载页](https://www.qcjcpt.com/downloads/geodomdesk/)单独提供归档。

将发布器的 `android_build_tools` 设为 Android SDK Build Tools 的绝对路径后，可在云端复查 APK 的包名、版本和签名证书。未配置时，证书由 Android 正式工作流核验，云端检查描述符、文件摘要和 APK 内容。

门户启用后，发布器先核对标记和旧服务状态，再切换下载页与门户，最后切换 `latest.json`。异常时查看 `status.json` 中的阶段和修订号，排除故障后重试。保留已签名版本目录和 `1.5.3-r14101` 兼容包，兼容包不参与自动更新。

提供 Windows 兼容包的站点升级前，请按 [发布器模板](config/publisher.example.json) 核对 `legacy_windows` 的 `version` 和 `url`，并补齐已验收的 `size`（字节）与 `sha256`。发布器会检查下载目录中的归档文件。未提供兼容包的站点可省略该项。

## 构建复用

日常开发保留同一工作树的 `source/target`。只改 Dart 界面时，在已备好原生库和桥接文件的 Flutter 调试会话中热重载。修改 Rust 后重新构建并重启应用。接口有变化时使用对应提交的 CI 桥接文件。不要混用不同修订的 DLL 和随包 CLI。

若相同参数下仍反复重编，可在单次命令的环境中设置 `CARGO_LOG=cargo::core::compiler::fingerprint=info`，查看第一个失效的输入。采用离线目录源时，注意构建脚本声明却未随包提供的路径，例如 `hwcodec` 的 `deps`。可用锁定提交及其子模块的本地 Git 缓存对照。保留锁文件和校验，不要用空目录掩盖输入缺失。

从客户端仓库根目录检查离线子库及编译耗时。省略 `--timings` 可关闭报告。

```sh
python3 -B distribution/packaging/run_rust_tests.py --offline --subcrates-only --timings
```

桌面端和独立 CLI 的 CI 各自保留两天 `cargo-timings-*` 诊断文件。本地报告位于 `source/target/cargo-timings/`，指定 `CARGO_TARGET_DIR` 时随目标目录移动。对照相同平台、工具链与构建参数，区分编译时间和测试执行时间。测试专用的 `isolated-test-config` 不进入交付程序。

独立 CLI 使用自己的 Rust 工具链和 `embedded-ssh`。默认仅缓存 Cargo 的注册表和 Git 依赖。确认仓库缓存有余量后，可将 GitHub Actions 仓库变量 `GEODOMDESK_CLI_TARGET_CACHE` 设为 `true`，复用相同平台、工具链、原生 ABI 和依赖输入下的外部编译依赖。两种模式分开存储。删除变量即可恢复默认模式。对比时把缓存下载、保存和排队耗时计入总时间，并检查桌面端和 Android 的缓存命中情况。

[原生依赖](packaging/native-dependencies/action.yml)按目标平台、主机工具链、vcpkg 提交、清单和覆盖配置匹配。Android 还核对 NDK 和依赖脚本。桌面端和独立 CLI 可共享同平台的 vcpkg 缓存。每次运行都由 vcpkg 检查 ABI。Desk 的 Rust 缓存另按工具链、依赖清单和编译选项区分，Android 包含 cargo-ndk 和 ARM64 脚本。只有 `main` 推送写入这些依赖缓存。合并后重新记录主线提交和修订号，构建并验证安装包，Android 使用正式签名。

[Windows Flutter engine](../.github/workflows/windows-engine.yml) 日志中的 `Windows engine source` 有三个取值。

- `cache` 表示本次恢复的缓存通过了输入和 DLL 校验。
- `artifact` 表示从本仓库 `main` 推送成功的 Build GeodomDesk 运行中复用。工作流仅需读取 Actions，按引擎、SDK、工具链、编译参数及补丁匹配，核对归档与 DLL 的 SHA-256。主线引擎产物申请保留 30 天，其余保留 2 天。
- `build` 表示按固定提交编译。首次运行、输入变化、文件过期或损坏且无可用副本，或无法确定来源时走这条路径。

更换 SDK 时更新工作流中的引擎提交，复核 ANGLE 的 DirectComposition 支持。打包时核对 SDK 的 `engine.version`，打包前和安装后均核对 DLL 的 SHA-256。

## Windows 窗口呈现

所有 Windows 窗口通过同一个 Flutter 引擎策略创建。ANGLE 使用 DirectComposition 和 DXGI FLIP_SEQUENTIAL，在创建绘制线程前处理合成表面初始化失败。无需根据机型、机盖状态或窗口用途配置。

窗口改变尺寸时，Flutter 等到新尺寸帧就绪，再让 ANGLE 原地调整交换链缓冲。固定尺寸的 DirectComposition 表面在第一次交换时只调整缓冲，完整绘制后再呈现。调整失败时才重建表面。升级引擎时需同时验证 `window-composition.patch` 和 `angle-resize.patch`，并在 Windows 测试中覆盖最大化、还原和连续拖动。

当任一窗口只能使用软件绘制时，共用解码器的会话在本次进程内改用 RGBA 帧，随后打开的窗口沿用软件绘制，已打开的窗口保持原有显示表面。每个窗口按显示器保留一张待处理的新帧。重新启动时再次检测，保留用户设置。排查驱动时可仅在本次启动的进程环境里设置 `GEODOMDESK_WINDOW_RENDERER=software`。

Windows 安装测试分别运行默认模式、强制软件模式和模拟 ANGLE 不可用的场景，核对实际渲染器、视频帧路径、窗口尺寸和内容。连接管理器空闲时保持隐藏，只检查初始化状态。
