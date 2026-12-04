# AGENTS.md

## 项目

- 映渡 Yingdu 是一个 Rust Edition 2024 的 Emby 和 Jellyfin 反代。后端在 `src/`，集成测试在 `tests/`，React 面板源码在 `frontend/src/`。
- 修改前端源码后，执行 `pnpm --dir frontend run build` 并带上生成的 `assets/app.js`。Rust 构建会嵌入这个文件和 `assets/console.css`。
- 保持已有 API 的 JSON 字段、上游兼容行为和 SQLite 数据可读性。需要调整 SQLite 结构时，新增 Diesel 迁移。勿提交真实 Cookie、令牌或本地配置。

## Rust 编码规则

本节根据 [tsukinaha/skills 的 Rust 规则](https://github.com/tsukinaha/skills/blob/main/rust.md) 整理。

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
