# 映渡 Yingdu 开发约定

## 项目

映渡是面向 Emby 和 Jellyfin 的播放网关，支持个人 115 或光鸭网盘播放，并提供用户面板和管理控制台。后端使用 Rust Edition 2024，面板使用 React。架构、播放分流和持久化约定见 [DESIGN.md](DESIGN.md)，运行和部署说明见 [README.md](README.md)。

## 代码入口

| 修改内容 | 入口 |
| --- | --- |
| 启动、配置与监听 | `src/main.rs`、`src/config.rs`、`src/admin.rs` |
| 媒体反代、上游协议与路径映射 | `src/proxy.rs`、`src/upstream.rs`、`src/mapping.rs` |
| 网盘查找、个人绑定与换链 | `src/resolver.rs`、`src/v115.rs`、`src/rapid115.rs`、`src/guangya.rs`、`src/portal/` |
| 面板会话、媒体账号与本地数据 | `src/portal.rs`、`src/account_management.rs`、`src/library.rs`、`src/*_store.rs`、`src/schema.rs`、`migrations/` |
| 求片、追剧日历与观影统计 | `src/media_requests.rs`、`src/media_automation.rs`、`src/watch.rs`、`src/watch_analytics.rs` |
| React 页面、样式与构建 | `frontend/src/`、`assets/console.css`、`frontend/build.mjs` |
| 代理与面板集成测试 | `tests/proxy.rs`、`tests/portal_features.rs` |

## 修改要求

- **协议与配置。** 保持已有 API 的 JSON 字段、枚举值、配置别名和上游兼容行为。迁移旧 YAML 时同时读取 `media_servers` 和 `emby_servers`。面板设置 API 继续使用 `emby_servers`。配置变更涉及用户填写方式时，同步检查初始化页面、后台设置和使用说明。
- **播放与身份。** 修改播放分流时分别验证 Emby 的 `PlaybackInfo` 改写与 Jellyfin 的原生播放、转码和 WebSocket 转发。发放网盘直链前，以经上游核验的用户身份和条目权限为依据，并保留个人绑定和播放会话的隔离。
- **SQLite。** 保持旧数据可读。表结构变更新增 Diesel `up.sql` 和 `down.sql`，同步更新 `src/schema.rs`，检查旧库升级和空库初始化。`YINGDU_DATABASE` 指定的 SQLite 同时保存站点设置、个人绑定、观影与求片等业务数据。
- **前端。** 修改 `frontend/src/` 后，通过构建重生成 `assets/app.js` 并随源码一起提交。Rust 直接嵌入 JS 和 `assets/console.css`，CI 校验 JS 产物与源码一致。
- **凭据。** 勿提交真实 Cookie、令牌、主机上的本地配置或数据库。用占位值和本地 mock 验证。API 和日志沿用现有脱敏处理。

## Rust 编码规则

- **模块边界。** 跨模块通过 trait 约定操作，或用纯数据 DTO 交换结果。划清职责和错误边界。优先用数据模型、trait 和消息类型表达不变量。
- **语言与质量。** 使用 Edition 2024 的写法。让状态、控制流和错误处理可以直接读懂。避免依赖隐含约定。谨慎使用 `#[must_use]`。不要新增 `#[allow(dead_code)]`。项目自身不得产生新的 Clippy 警告，依赖自身产生的警告除外。
- **依赖版本。** 在 `Cargo.toml` 新增或改动有版本号的依赖时，写出主版本、次版本和补丁版本，例如 `0.14.4`。
- **导入。** 普通类型导入后用短名。同名时优先取有意义的别名，必要时保留一级模块限定。函数可以用所属模块限定。避免在使用处展开完整的 `crate::...` 路径。Edition 2024 prelude 已提供的项直接使用。
- **错误与日志。** 错误变量优先命名为 `err`，同一作用域有冲突时，用 `rollback_err` 这类明确的名字。调用 `info!`、`warn!`、`error!` 时，同名字段用 `%err`、`?value` 等简写。
- **克隆。** 对实现 `Clone` 的对象调用 `value.clone()`，包括 `Arc`。避免使用 `Type::clone(&value)`。
- **函数归属。** 让主要操作对象持有对应的方法或关联函数。外部类型需要承载本项目逻辑时，用本地 newtype 表达。Serde 的 `deserialize_with`、`serialize_with`、`skip_serializing_if` 回调可以保留为普通函数。
- **类型选择。** 有限的状态、模式和外部固定标签用枚举表达。在 API 或数据库边界显式转换，并保留既有序列化值。
- **异步 trait。** 静态分发的 trait 方法声明为 `fn … -> impl Future<Output = …> + Send`。实现使用 `async fn`。共用逻辑可提取成私有 `async fn` 直接调用。需要 `dyn Trait` 或对象安全时可以用 `async-trait`。
- **测试模块。** 单元测试模块以 `#[cfg(test)] mod tests` 放在文件末尾。优先用 `use super::*` 取父模块里的符号。测试额外需要的项在测试模块中导入。不要为了测试在父模块增加重导出。
- **文档。** 为公开 trait、关键数据结构和用途不直观的枚举变体写简短的 `///`。复杂或兼容逻辑的注释解释保留这段逻辑的原因。
- **格式。** 所有 Rust 代码都用 `cargo fmt` 格式化。

## 提交前验证

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
```

前端有改动时，使用 Node.js 24 和 `frontend/package.json` 声明的 pnpm 版本执行以下命令，并检查产物差异。

```sh
pnpm --dir frontend install --frozen-lockfile
pnpm --dir frontend run build
git diff -- assets/app.js
```
