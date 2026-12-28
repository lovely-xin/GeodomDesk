# GeodomLink

GeodomLink 供两台可互相访问的设备交换协作状态。现场人员确认申请后，双方可以发送“需要协助”“已收到”等固定状态，也可以在本机读取对端状态。内网可独立使用，无需 GeodomDesk 账号、系统服务或预设密码。

## 第一次连接

1. 下载同一版本的 [Windows x64 或 Linux x64 便携包](https://github.com/lovely-xin/GeodomDesk/releases/tag/link-v0.3.1)，核对同名 `.sha256` 文件并完整解压。Windows 打开 `GeodomLink.exe`，Linux 桌面运行 `./geodomlink`。无桌面时可用包内的 `geodomlink-cli console`。
2. 现场选择对方可达的本机内网 IPv4 地址，创建邀请。默认端口为 41866，填 0 可自动分配。通过可信渠道直接交给对方。每份邀请限一台设备，5 分钟内有效。
3. 加入方粘贴邀请，按需申请长期互信。现场与对方核对设备标识，选择“仅本次”“同意并互信”或“拒绝”。长期互信需要双方同意。
4. 双方看到会话就绪后即可发送状态。结束时点“断开”。下次协作时，已互信的设备可在接入端开放原地址后直接重连。

程序随当前用户手动打开和关闭。互信只适用于协作和本机只读状态映射，不授予系统账号、终端、任意端口转发或跨设备跳转权限。

- [日常使用](docs/usage.md)包括重连、撤销、现场控制台和故障处理。
- [本机命令参考](docs/cli.md)说明如何查询指定会话和安全地回收本次创建的资源。
- [版本记录](CHANGELOG.md)列出各版变化。升级时先退出旧版，使用原系统用户和配置目录，窗口和本机 CLI 始终取自同一个包。

## 源码与许可

Copyright (C) 2026 cn.geodom. GeodomLink 与 GeodomDesk 共用 GNU AGPL 第 3 版（`AGPL-3.0-only`）。[对应源码](https://github.com/lovely-xin/GeodomDesk/tree/link-v0.3.1)中的 `link/docs/build.md` 说明构建和验证方法。许可全文见源码根目录或程序包内的 `LICENSE`。程序包另含 `THIRD-PARTY-NOTICES.txt` 和 `data/flutter_assets/NOTICES.Z`，各组件保留原版权和许可。
