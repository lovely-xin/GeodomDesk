# 构建与复验

在仓库或对应源码包的 `link/` 下操作。保留同级的 `LICENSE` 和 `shared/windows/`，后者提供 Windows 共享窗口代码。Link 的 Rust 和 Flutter 工程独立构建，无需编译 Desk。发布版本以 `Cargo.toml` 为准，`desktop/pubspec.yaml` 使用相同基础版本，`CHANGELOG.md` 按基础版本分节。

本项目使用 Rust 1.85.1、Flutter 3.24.5 和各平台的 Flutter 桌面构建工具链。源代码带 Cargo 和 Dart 锁文件。常规测试使用 Python 3 标准库。独立窗口测试在 Windows 上另需 pywin32，在 Linux 上另需 GTK3、PyGObject、Xvfb、xauth、xwininfo 和中文字体。发布的桌面端和 CLI 不依赖 Python。

## 1. 检查源码

在 `link/` 运行下列命令。Windows 使用开发者 PowerShell，Linux 使用本机终端。

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --lib
cargo build --locked --release
cd desktop
flutter pub get --enforce-lockfile
dart format --output=none --set-exit-if-changed lib test
dart analyze lib test
flutter test --no-pub --reporter expanded
```

在 `desktop` 目录按系统选择 `flutter build windows --release --no-pub` 或 `flutter build linux --release --no-pub`。再回到 `link/`。

## 2. 组合运行包

用 `tools/package.py` 从 Rust、Flutter 的发布目录组装便携包。将 `FLUTTER_ROOT` 设为 Flutter SDK 根目录，Windows 另将 `VC143_CRT` 设为匹配的 `Microsoft.VC143.CRT` x64 目录。

Windows 开发者 PowerShell 使用以下命令。

```powershell
python tools/package.py --target x86_64-pc-windows-msvc --ui desktop/build/windows/x64/runner/Release --rust target/release --flutter "$env:FLUTTER_ROOT" --crt "$env:VC143_CRT"
```

Linux x64 使用以下命令。

```sh
python3 tools/package.py --target x86_64-unknown-linux-gnu --ui desktop/build/linux/x64/release/bundle --rust target/release --flutter "$FLUTTER_ROOT"
```

默认输出到 `dist/`。包中包括窗口、动态库、CLI、Flutter 数据、[上手说明](../README.md)、[版本记录](../CHANGELOG.md)、[使用说明](usage.md)、[命令参考](cli.md)、项目许可和第三方声明。使用完整仓库时，`.github/workflows/build-link.yml` 在解压复验后生成外部 SHA-256 校验文件。双平台发布标签为 `link-v<版本>`。发布的对应源码保留上述同级目录。

## 3. 复验成品

```sh
python -B verification/pair_smoke.py <解压后的程序目录>
python -B verification/agent_smoke.py <程序目录> [上一版本程序目录]
python -B verification/resilience.py <程序目录> --expiry
python -B verification/waiters.py <程序目录>
python -B verification/rebind.py <程序目录> --rounds 12
python -B verification/latency.py <程序目录> --rounds 12
python -B verification/performance.py <旧版目录> <新版目录> --devices 128 --samples 100
```

命令中的尖括号为必填参数，方括号为可选项。以上脚本均在临时目录创建独立身份，只连接本机回环地址。它们用独立进程加载真实动态库并调用包内 CLI。请保留 Python 断言，使用默认运行模式。

- `pair_smoke.py` 检查配对、双向识别、状态收发、并发复用、映射、重启、暂停和撤销。
- `agent_smoke.py` 检查 CLI 成败、带上限的等待、四路并发、过期请求隔离和正常退出。额外传入前一版本目录可交换两端角色验证兼容性，再直接升级原配置，核对身份、名称和地址。
- `resilience.py` 只终止脚本自身创建的临时子进程。验证同一配置独占、端口冲突、身份文件损坏、撤销保存失败后重试、异常退出和第三方会话隔离。`--expiry` 增加一次真实的恢复窗口超时测试，约需 35 秒。
- `waiters.py` 启动 13 个独立等待进程，检查满载时快速查询、取消释放名额，以及一次批准唤醒其余调用。
- `rebind.py` 交替撤销并重新绑定固定端口，确认旧请求不会关闭新映射。
- `latency.py` 对每个方向重复发送不同状态。接收端每隔约 5 毫秒检查一次，记录从发出命令到首次观察到新值的时间。第二个位置参数可指定另一版本的加入端。
- `performance.py` 用相同临时目录对比两版的空闲刷新和前 12 条设备。每组计时包含 Python 进程通信、原生调用和 JSON 解码。每项记录 5 组单次平均耗时的中位数。
- Linux 上运行 `python3 -B verification/console_smoke.py <程序目录>`，在两个独立伪终端检查临时协作、长期互信、重开，以及撤销保存失败时的退出拦截和重试。
- Windows 上运行 `python -B verification/windows_wsl.py <Windows程序目录> <Linux绝对目录> <WSL发行版>`，使用 WSL 回环转发验证双向状态等待、复用、映射和撤销。

Windows 使用独立测试桌面验证窗口创建和关闭，不切换当前桌面。窗口测试使用临时身份。部分轮次连续提交三次关闭请求，验证并发关闭只清理一次。

```powershell
python -B verification/windows_window.py <程序目录>
python -B verification/windows_window.py <程序目录> --paired --repeat 9
```

Linux 可以额外在独立虚拟屏幕启动打包后的 Flutter 窗口。脚本拒绝在普通桌面运行。

```sh
xvfb-run -a -s "-screen 0 1280x820x24 -nolisten tcp" env -u WAYLAND_DISPLAY GDK_BACKEND=x11 LIBGL_ALWAYS_SOFTWARE=1 /usr/bin/python3 verification/linux_window.py <程序目录> [截图路径]
```

在上述命令末尾加 `--paired`，可验证有互信记录的桌面窗口。测试会在隔离配置中创建同伴、恢复接入、等待真实状态收发，随后关闭窗口并核对对端映射释放。使用 `--paired --repeat 18` 在不同刷新和心跳时段重复测试。每次使用独立进程及新配置。

运行正式更新前，按实际部署环境补做跨主机连接、权限和防火墙核对。日常开发和隔离检查均不修改现有 GeodomDesk 的服务、网络规则或配置。

## 代码与回归范围

- `src/identity.rs` 和 `src/store.rs` 管理本机身份和互信。用绝对路径 `GEODOMLINK_HOME` 隔离手工测试，Linux 目录权限用 0700。验证临时授权在会话结束后失效，重启保留已保存的互信、设备更名和地址，身份变化需重新配对。
- `src/transport.rs`、`src/state.rs` 和 `src/mapping.rs` 管理连接、状态和回环映射。测试并发复用、短暂断网、恢复到期、迟到的探测与撤销。已有会话或端口被替换后，旧请求不能接管新资源。
- `src/ipc.rs`、`src/agent.rs` 处理本机控制和等待，`src/native.rs` 对接可选的 Desk CLI。检查查询延迟、超时和等待取消不会阻塞其他申请。确认关闭显式映射前后均要核对归属。
- `desktop/` 通过 FFI 访问 Rust 核心。验证键盘查找、同名人工选择、长目录、端口冲突和会话更换。窗口关闭要释放对应资源，撤销保存失败需先停用授权并提示重试。

[历史验证记录](validation.md)列出实际环境、观测方法和未测范围。新版须对解压后的程序重新验证。
