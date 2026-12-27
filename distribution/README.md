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
- Windows 和 Ubuntu 安装包附带 CLI。独立版另启用 `embedded-ssh`，发布正文从[独立版更新记录](../docs/standalone-cli-changelog.md)提取当前版本的变更。其包内清单与外部压缩包校验见[独立版说明](../docs/standalone-cli.md)。
- Link 单独维护 Rust 和 Flutter 版本，按基础版本从 `link/CHANGELOG.md` 提取发布正文。构建及随包文档见 [Link 构建说明](https://github.com/lovely-xin/GeodomDesk/blob/main/link/docs/build.md)。

## 候选包与重试

拉取请求和手动任务通过检查后，从对应运行的 Artifacts 下载候选包。Android 候选包使用调试签名，适合在隔离设备上验证，不能覆盖正式安装。三端严格使用 Flutter 锁文件，Android 正式签名前还会执行调试构建和单元测试。推送说明包含 `[cli-only]` 时，主程序只检查桌面端，独立 CLI 仍按自身路径触发。

主程序沿用 `(run_number + 141) × 100 + run_attempt` 分配修订号。上传中断时优先重跑失败作业，复用同一次运行的候选包。工作流只补传缺件，逐项复核大小和 SHA-256。遇到同名异内容或更高主程序修订时停止。三端安装包与源码齐备后，才更新同一标签的 `geodomdesk-build.json`。换包需使用新修订，保留旧版文件。

只有主程序更新仓库的 Latest。独立 CLI 和 Link 已发布的标签均冻结，Link 同版本的其他提交只保留候选包。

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

## Windows 窗口呈现

[Windows Flutter engine](../.github/workflows/windows-engine.yml) 从指定的 Flutter 引擎提交构建 DLL。工具链和补丁不变时复用缓存。更换 SDK 时，更新工作流中的引擎提交，复核 ANGLE 的 DirectComposition 支持，并用对应版本重跑三端检查。打包时核对 SDK 的 `engine.version`，打包前和安装后均核对 DLL 的 SHA-256。

所有 Windows 窗口通过同一个 Flutter 引擎策略创建。ANGLE 使用 DirectComposition 和 DXGI FLIP_SEQUENTIAL，在创建绘制线程前处理合成表面初始化失败。无需根据机型、机盖状态或窗口用途配置。

窗口改变尺寸时，Flutter 等到新尺寸帧就绪，再让 ANGLE 原地调整交换链缓冲。固定尺寸的 DirectComposition 表面在第一次交换时只调整缓冲，完整绘制后再呈现。调整失败时才重建表面。升级引擎时需同时验证 `window-composition.patch` 和 `angle-resize.patch`，并在 Windows 测试中覆盖最大化、还原和连续拖动。

当任一窗口只能使用软件绘制时，共用解码器的会话在本次进程内改用 RGBA 帧，随后打开的窗口沿用软件绘制，已打开的窗口保持原有显示表面。每个窗口按显示器保留一张待处理的新帧。重新启动时再次检测，保留用户设置。排查驱动时可仅在本次启动的进程环境里设置 `GEODOMDESK_WINDOW_RENDERER=software`。

Windows 安装测试分别运行默认模式、强制软件模式和模拟 ANGLE 不可用的场景，核对实际渲染器、视频帧路径、窗口尺寸和内容。连接管理器空闲时保持隐藏，只检查初始化状态。
