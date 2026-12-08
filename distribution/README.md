# 构建与分发

客户端的 Rust、Flutter 和本地依赖源码集中在 `source/`。共享传输和协议实现在 `source/libs/hbb_common/`，项目功能直接在对应源码模块维护。

- `config/` 包含公开更新通道、Android 图标、打印机依赖和发布服务模板。
- `packaging/` 负责安装包、对应源码归档及产物验证。
- `release/` 负责构建版本、GitHub Release、下载入口和签名更新。
- `tests/` 覆盖安装、命令行、版本及签名下载流程。

## 构建入口

在 `source/Cargo.toml` 维护客户端版本，在 `source/flutter/pubspec.yaml` 同步应用基础版本。CI 为每次构建分配 `GEODOMDESK_BUILD_NUMBER`，并记录源码提交。Windows 和 Ubuntu 安装包附带 CLI，独立 CLI 通过 `embedded-ssh` 启用内置 SSH。

`Build GeodomDesk` 构建和验证 Windows、Ubuntu 和 Android。`Build standalone GeodomDesk CLI` 验证 Windows 和 Ubuntu 命令行包。主线通过检查后发布 Release。同一工作流中重跑失败作业可以继续使用已经成功的构建产物。

官网安装包和自动更新包预置服务器连接参数。首次安装可使用自动生成的一次性密码，管理员可按设备设置永久密码。升级沿用设备已有的密码设置，发布校验拒绝带有预设设备密码的构建配置。

云端从本项目的 Release 取得匹配文件，验证大小和 SHA-256 后生成 Ed25519 签名清单，再切换官网与自动更新入口。签名私钥由部署环境管理。

旧版 Windows 兼容包通过[官网下载页](https://www.qcjcpt.com/downloads/geodomdesk/)提供归档。
