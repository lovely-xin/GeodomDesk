# 构建与分发

客户端的 Rust、Flutter 和本地依赖源码集中在 `source/`。共享传输和协议实现在 `source/libs/hbb_common/`，项目功能直接在对应源码模块维护。

- `config/` 包含公开更新通道、Android 图标、打印机依赖和发布服务模板。
- `packaging/` 负责安装包、对应源码归档及产物验证。
- `release/` 负责构建版本、GitHub Release、下载入口和签名更新。
- `tests/` 覆盖安装、命令行、版本及签名下载流程。
- `windows/engine/` 保存 Windows 窗口呈现补丁，随客户端的对应版本维护。

## 构建入口

在 `source/Cargo.toml` 维护客户端版本，在 `source/flutter/pubspec.yaml` 同步应用基础版本。CI 为每次构建分配 `GEODOMDESK_BUILD_NUMBER`，并记录源码提交。Windows 和 Ubuntu 安装包附带 CLI，独立 CLI 通过 `embedded-ssh` 启用内置 SSH。

| 工作流 | 职责 |
| --- | --- |
| [Build GeodomDesk](../.github/workflows/build-client.yml) | 构建和验证 Windows、Ubuntu、Android 客户端及桌面端随包 CLI。 |
| [Windows Flutter engine](../.github/workflows/windows-engine.yml) | 为 Windows 客户端构建或复用与 SDK 匹配的引擎。 |
| [Build standalone GeodomDesk CLI](../.github/workflows/build-standalone-cli.yml) | 单独构建和验证 Windows、Ubuntu 命令行包。 |

手动验证客户端分支时，选择 `validation_only`，需要 Android 时同时选择 `validate_android`。可填写 `expected_sha` 锁定提交。验证模式跳过 Release，主线正式构建通过检查后发布。同一工作流中重跑失败作业可以继续使用已经成功的构建产物。

官网安装包和自动更新包预置服务器连接参数。首次安装可使用自动生成的一次性密码，管理员可按设备设置永久密码。升级沿用设备已有的密码设置，发布校验拒绝带有预设设备密码的构建配置。

云端从本项目的 Release 取得匹配文件，验证大小和 SHA-256 后生成 Ed25519 签名清单，再切换官网与自动更新入口。签名私钥由部署环境管理。

### Windows 旧系统兼容包

在 Build GeodomDesk 手动选择 `windows_legacy`，使用当前提交构建 Win7 SP1 / 8 / 8.1、Server 2008 R2 SP1–2012 R2 x64 兼容包。工作流复用主线桥接、安装和窗口测试，单独校验旧版引擎、启动依赖和随包 CLI，跳过标准版引擎、Ubuntu、Android 与发布任务。兼容包使用 Rust 官方的 `x86_64-win7-windows-msvc` 目标和 Flutter 3.24.5。仅在兼容构建内用固定日期的 nightly 和 `rust-src` 编译标准库，沿用主线 `Cargo.lock`。升级工具链时须重新检查旧系统启动导入表和实机首帧。

从 `geodomdesk-windows-legacy` 构建产物取得 EXE 和 SHA-256 文件。先比对摘要，在隔离的旧系统上复测安装、服务、远控首帧、重连、CLI 及 TCP 转发。兼容包不接收标准版自动更新，用户可从「设置 → 关于 → 下载」访问[官网下载页](https://www.qcjcpt.com/downloads/geodomdesk/)。

## Windows 窗口呈现

`Windows Flutter engine` 从指定的 Flutter 引擎提交构建 DLL。工具链和补丁不变时复用缓存。更换 SDK 时，更新工作流中的引擎提交，复核 ANGLE 的 DirectComposition 支持，并用对应版本重跑三端检查。打包时核对 SDK 的 `engine.version`，打包前和安装后均核对 DLL 的 SHA256。

所有 Windows 窗口通过同一个 Flutter 引擎策略创建。ANGLE 使用 DirectComposition 和 DXGI FLIP_SEQUENTIAL，在创建绘制线程前处理合成表面初始化失败。无需根据机型、机盖状态或窗口用途配置。

窗口改变尺寸时，Flutter 等到新尺寸帧就绪，再让 ANGLE 原地调整交换链缓冲。固定尺寸的 DirectComposition 表面在第一次交换时只调整缓冲，完整绘制后再呈现。调整失败时才重建表面。升级引擎时需同时验证 `window-composition.patch` 和 `angle-resize.patch`，并在 Windows 测试中覆盖最大化、还原和连续拖动。

当任一窗口只能使用软件绘制时，共用解码器的会话在本次进程内改用 RGBA 帧，随后打开的窗口沿用软件绘制，已打开的窗口保持原有显示表面。每个窗口按显示器保留一张待处理的新帧。重新启动时再次检测，保留用户设置。排查驱动时可仅在本次启动的进程环境里设置 GEODOMDESK_WINDOW_RENDERER=software。

Windows 安装测试分别运行默认模式、强制软件模式和模拟 ANGLE 不可用的场景，核对实际渲染器、视频帧路径、窗口尺寸和内容。连接管理器空闲时保持隐藏，只检查初始化状态。
