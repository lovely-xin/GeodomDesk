# GeodomDesk 原生客户端与 Flutter

## 源码入口

| 位置 | 职责 |
| --- | --- |
| `src/rendezvous_mediator.rs`、`src/client/` | 信令、连接和控制端会话 |
| `src/server/` | 被控端连接、音视频、输入、剪贴板和网络服务 |
| `src/bin/geodomdesk-cli.rs`、`src/terminal_exec/`、`src/port_forward.rs` | CLI 入口、终端和端口转发 |
| `src/platform/` | 平台差异。平台逻辑集中维护，共享入口只做必要的分发 |
| `libs/hbb_common/` | 客户端与服务端共用的协议、传输和基础配置。两仓分别维护，改协议要对照两端 |
| `libs/base/` | 客户端专用功能、消息协议、文件传输和平台代码。选项统一从 `base::config::keys` 导入 |
| `libs/scrap/`、`libs/enigo/`、`libs/clipboard/` | 屏幕采集、输入、剪贴板 |
| `flutter/lib/` | `desktop/`、`mobile/` 为平台界面，`common/`、`models/` 为共享组件与模型。`src/ui/` 为旧 Sciter 界面 |

## 改动边界与评审

- 先看现有路径和所有调用方。问题局限在一个功能时优先在该模块修复，状态放在使用它的地方。功能关闭或不支持时保留原路径。不要让无关调用方为新签名传入占位值。
- 新逻辑收在所属模块，共享入口保持简短。少量重复可以接受，避免为新功能重写成熟路径。改共享 trait、结构体或接口时说明局部修复为何不可行。引入排序、过期或复用规则前，逐个检查读取方。
- 评审发现本轮引入的问题时，先简化原改动。按实际后果判断优先级。崩溃、数据丢失、权限问题和用户报告的问题优先复现。罕见场景若能明确报错或使用确定的默认值，避免为维持偏好引入跨组件状态。
- 普通修复中，低风险边界问题就地处理。涉及新状态、生命周期或结构调整的额外需求，先核对是否在授权范围内。对范围外的低影响问题，在 PR 说明限制。若多轮评审后非测试差异较初版增长超过一半或增加新的状态种类，推送前与维护者确认扩大范围的必要性，沿用已有明确授权。
- 提交前逐文件核对实际行为变化，移除本次引入的无关重排或格式化。更新子模块时检查准确的提交范围。说明受影响的旧路径、必要性和回归验证。评审 PR 先用 `gh pr diff` 核实改动归属，复审先读作者回复。既有问题单列，区分实际损失和界面表现。

## Rust 与异步任务

- 沿用模块惯例，优先借用、`Result` 和 `?`，按需引入依赖。生产代码避免 `unwrap()`、`expect()`，测试及仅涉及锁中毒的取锁可例外。错误必须传播、处理或明确降级。
- 同一作用域内每个 crate 的导入合并为一组 `use`，如 `use base::{fs, message_proto::*}`。不同 `#[cfg]` 与 `pub use` 分开。迁移导入时并入已有分组，平台局部依赖可放函数内。
- 复用 Tokio 运行时，禁止嵌套、在工具函数中隐式创建运行时、在异步路径调用 `Runtime::block_on()` 或 `std::thread::sleep()`。锁不跨 `.await`。并发用 `tokio::spawn` 或通道，阻塞工作交给 `spawn_blocking` 或专用线程。
- `debug` 及以上会写入日志。逐帧、逐包、输入事件、循环和对端可控制的高频路径使用 `log::trace!`。需留存的故障用 `hbb_common::throttled_log!(interval, level, ...)` 汇总次数。多个记录共用一次判断时再用 `hbb_common::log_throttle::LogThrottle`。
- 注释只写难以从代码看出的理由、平台约束、兼容处理和安全前提。优先通过命名表达行为。

## Flutter 桥接与 Web

原生会话由 Rust 驱动。修改 `src/flutter_ffi.rs` 时核对 Dart 包装与签名。原生桥接由 CI 用固定版本的 `flutter_rust_bridge_codegen` 生成，本地不运行生成器。`flutter/lib/generated_bridge.dart`、`src/bridge_generated.rs` 和 `src/bridge_generated.io.rs` 的本地调试改动不随提交交付。

维护 Flutter Web 兼容接口时手写 `flutter/lib/web/bridge.dart` 对应方法，沿用 `SyncReturn<T>`、`Future<T>` 和 `dart:js` 约定。共享 Dart 代码走 `bind`。用 `js.context` 在初始化时注册一次 JS 回调，参考 `onLoadAbFinished`。按能力选择 JS 实现或明确的空操作。

GeodomDesk 正式网页端是独立的 `web/` 工程。上游 Flutter Web 的 `flutter/web/js/` 属于独立 JS 运行层，当前仓库未跟踪该目录。该运行层的单窗口会话及 Jest 用例在对应源码里维护。不要在共享界面散布 JS 分支，也无需将原生 Rust 会话编译为 WebAssembly。

## 测试

- 修复优先用最小回归用例复现旧行为，断言用户或 API 可见结果。通常 1–3 个用例即可。测试差异大于修复两倍时先简化准备过程。未经要求不为单个修复增加专用测试框架、生产钩子或模拟层。
- Rust 单元测试放在实现附近的 `#[cfg(test)]` 模块。平台或 feature 限制跟随被测实现，纯函数可用 `#[cfg(any(feature = "...", test))]`。核对 `../distribution/packaging/run_rust_tests.py` 和 `../.github/workflows/build-client.yml` 的包、平台、特性与过滤器，确认新测试确实运行。缺失时补对应测试入口。
- Dart 用例放在 `flutter/test/*_test.dart`。CI 在 VM 上运行 `flutter test`，仅浏览器用例需要独立验证。

## 本地化

`src/lang/` 中，补译只填空值，不改键名、现有译文、`template.rs` 或人工维护的 `it.rs`。英文来源优先取 `en.rs` 非空值，否则用键名。保留占位符、转义序列、品牌和技术标识。URL 从 `en.rs` 原样复制。

新增功能键使用英文句首大写，保留缩写和旧键大小写。追加到 `template.rs` 及各语言表末尾，模板、意大利语和不确定的译文留空。仅当英文显示文本与键名不同时才在 `en.rs` 增加映射。
