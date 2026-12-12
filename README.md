# GeodomDesk

基于 RustDesk 的独立远程工具，支持 Windows x64、Ubuntu amd64 和 Android ARM64，可与官方客户端共存。

## 主要特性

- **固定连接**：客户端使用编译时配置的服务器地址、公钥和 API。
- **独立运行**：应用名称、图标、服务、安装目录、配置、IPC 和辅助进程独立。
- **协议兼容**：沿用官方设备 ID、加密、打洞、中继及 WebSocket 实现。
- **登录引导**：服务端要求账号登录时打开登录窗口，停止无效重试。
- **克隆修复**：Ubuntu 配置记录独立硬件绑定，保留手动修改 ID 的能力，仅在检测到硬件变化时修复副本 ID。
- **资料迁移**：新安装首次启动自动导入；设置中仍可手动导入。两者只接受 ID 服务器公钥匹配的设备资料，保留独立设置。
- **ID 恢复**：在“更改 ID”旁恢复自动分配的默认 ID，服务端确认可用后切换，保留密码和个人设置。
- **独立版本**：项目维护客户端版本，构建序号用于同一版本的修复更新。
- **可信更新**：独立更新通道，保留 Ed25519 签名、SHA-256 和下载大小校验。

## 构建与发布

`source/` 是可直接维护的客户端源码。**Build GeodomDesk** 从当前项目提交构建 Windows、Ubuntu 和 Android，支持拉取请求验证和手动触发。

三种平台通过构建和产物校验后发布 Release。云端核对原生安装文件的来源和摘要，生成签名更新清单，再切换下载和更新指针。

Windows 和 Ubuntu 的独立 CLI 发布包内附 Codex 技能。也可以直接从仓库复制 [GeodomDesk CLI 技能](skills/geodomdesk-cli)，按[安装说明](skills/INSTALL.md)启用。

## 开发与维护

| 任务 | 入口 |
| --- | --- |
| 使用客户端、查看版本变化 | [使用说明](USER_GUIDE.md) · [更新日志](CHANGELOG.md) |
| 修改客户端 | [Rust 核心](source/src/) · [Flutter 界面](source/flutter/) · [公共库](source/libs/) |
| 维护命令行 | [发行版和参数](docs/standalone-cli.md) · [能力与验证](docs/cli-evolution.md) · [可靠性](docs/cli-reliability.md) · [独立版更新日志](docs/standalone-cli-changelog.md) |
| 构建和分发 | [构建说明](distribution/README.md) · [安装包](distribution/packaging/) · [发布工具](distribution/release/) · [验证用例](distribution/tests/) |
| 调整 Windows 窗口呈现 | [引擎补丁](distribution/windows/engine/) · [原生窗口](source/flutter/windows/runner/) · [安装与重绘验证](distribution/tests/windows/) |
| 查看许可 | [AGPL-3.0](LICENSE) |

本项目沿用 RustDesk 的 AGPL-3.0 许可，对应修改后的源码随版本分发。
