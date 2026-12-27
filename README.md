# GeodomDesk

GeodomDesk 是基于 RustDesk 的远程桌面客户端。可与 RustDesk 共存，分别保存服务、设置和设备资料。连接服务器、公钥和更新通道由发行包配置。

## 开始使用

1. 从[官网下载页](https://www.qcjcpt.com/downloads/geodomdesk/)选择 Windows x64、Ubuntu amd64 或 Android ARM64。使用旧版 Windows 时请先核对[系统要求](USER_GUIDE.md#安装)。
2. 双方打开客户端，按提示登录。请对方提供设备 ID，在控制端输入 ID 并发起连接。
3. 被控端核对申请人和连接类型后接受，或按设备设置使用远程访问密码。结束时断开会话。详见[使用说明](USER_GUIDE.md)和[更新日志](CHANGELOG.md)。

Windows 和 Ubuntu 安装包附带 `geodomdesk-cli`。无桌面安装时可用[独立 CLI](docs/standalone-cli.md)，随包附带 [Codex 技能](skills/INSTALL.md)。内网只需交换协作状态时，可单独使用 [GeodomLink](https://github.com/lovely-xin/GeodomDesk/tree/main/link)。

## 开发与维护

| 任务 | 入口 |
| --- | --- |
| 修改客户端 | [Rust 核心](source/src/) · [Flutter 界面](source/flutter/) · [公共库](source/libs/) |
| 排查远控画面和输入 | [性能与诊断](docs/video-performance.md) · [Windows 引擎补丁](distribution/windows/engine/) · [原生窗口](source/flutter/windows/runner/) |
| 维护命令行 | [能力与验证](docs/cli-evolution.md) · [连接与故障恢复](docs/cli-reliability.md) · [独立版更新日志](docs/standalone-cli-changelog.md) |
| 构建与分发 | [各产品构建入口](distribution/README.md) · [安装包](distribution/packaging/) · [发布工具](distribution/release/) · [验证用例](distribution/tests/) |
| 维护 GeodomLink | [独立构建与验证](https://github.com/lovely-xin/GeodomDesk/blob/main/link/docs/build.md) · [Windows 共享代码](shared/windows/) |

本项目沿用 RustDesk 的 [GNU AGPL 第 3 版许可](LICENSE)。各版本随附对应源码，第三方组件保留各自的版权与许可。
