# 映渡 Yingdu 设计

映渡在播放器与 Emby 或 Jellyfin 之间提供媒体反代。媒体上游提供用户身份、访问权限和媒体元数据。映渡处理匹配的播放请求，为已绑定个人网盘的用户生成并固定一条网盘媒体地址，再由映渡把媒体流回传给播放器。普通 HTTP 路径映射仍可直接跳转。用户面板提供个人绑定、收藏、求片、追剧日历和观影记录，管理控制台负责配置和运营。

## 进程与监听

```mermaid
flowchart LR
    Browser[浏览器] --> Panel[面板监听]
    Player[播放器] --> Proxy[媒体代理监听]
    Panel --> Runtime[Runtime]
    Runtime --> Proxy
    Panel --> Media[Emby 或 Jellyfin]
    Proxy --> Media
    Proxy --> Resolver[115 或光鸭解析器]
    Resolver --> Drive[网盘主号与个人账号]
    Proxy -->|按播放租约取流| Drive
    Drive -->|媒体流| Proxy
    Proxy -->|媒体流| Player
    Panel --> Library[(SQLite)]
    Resolver --> Library
    Proxy --> Library
    Runtime --> Integrations[TMDB 与 MoviePilot]
```

- `main` 打开 `YINGDU_DATABASE` 指定的 SQLite 文件，默认使用工作目录的 `library.sqlite3`。新部署在 `/setup` 用日志里的初始化码创建管理员。旧 YAML 只在数据库尚无设置时用于迁移。`Runtime` 持有配置、SQLite 句柄、面板会话和媒体代理监听集合。管理端口同时承载用户面板、管理控制台及其 API。
- 每条启用的媒体服务器配置有一个代理端口，对应一个 `Proxy` 和上游地址。同一个代理端口可以发布多条播放线路。`playback_lines` 保存公开入口，上游 `host` 保存实际转发目标和上游基础路径。旧配置的 `public_address` 可作为一条公开线路。
- 保存设置时，后端验证候选配置并预绑定新增媒体端口，再在同一 SQLite 事务中写入设置和更新网盘索引作用域。提交后发布新配置快照，沿用的监听承接新请求，移除的监听排空连接。准备或写入失败时，现有监听继续使用旧配置。监听地址、管理端口与终端日志级别在进程重启后应用。

启动入口和配置应用见 [src/main.rs](src/main.rs)、[src/config.rs](src/config.rs) 和 [src/admin.rs](src/admin.rs)。

## 请求分流与播放授权

| 请求 | Emby | Jellyfin |
| --- | --- | --- |
| `/Items/{id}/PlaybackInfo` | 请求上游，根据取流所用的同一分流规则改写可接管的媒体源，其他媒体源保留原生设置。改写地址带上播放会话，结果按请求上下文缓存 | 保留上游响应中的媒体源、播放会话和转码决定 |
| 视频或音频流、`/Items/{id}/Download` | 在可接管的 `GET` 或 `HEAD` 上查找媒体源并处理路径，缺少可选媒体源时交回上游 | 只接管符合配置的静态直放（`Static=true`）和下载，普通上游本地媒体、转码以及要求额外打开流程或请求头的媒体源继续走上游 |
| 常规 API、字幕与 WebSocket | 普通响应流式转发，WebSocket 双向透传 | 普通响应流式转发，WebSocket 双向透传，保留上游基础路径 |
| `/d/<path>`、`/r/<path>` | 旧的独立路径入口返回 `403` | 同左 |

代理从媒体请求中提取凭据，通过上游查询当前用户和播放或下载权限。对于经代理登录过的 Emby 用户，`PlaybackLogins` 可提供该令牌对应的用户 ID，供代理向 `/Users/{id}` 重新核验。接管媒体请求时使用核验后的身份查询 `PlaybackInfo`，Jellyfin 另查 `/Items/{id}` 确认条目访问权限。账号到期和播放器 User-Agent 规则在媒体代理入口检查。旧 Pley 线路停用，旧 Pley 令牌会被拒绝。

`Mapping` 按最长路径前缀应用 `filepath_mapping`，并识别 `local_filepath`、`direct_path` 与 CloudDrive 挂载路径。启用 `strm_link` 时，`StrmIndex` 从 `library_roots` 定位 `.strm` 文件并读取目标。存在同名时优先用可唯一匹配的路径，本地文件也须位于配置的媒体根目录内。旧光鸭 `/playgy/<文件 ID>/…` 地址会解析为文件 ID，普通 HTTP 目标可直接跳转。映射结果以 `Target` 交给播放分支处理。

### 播放租约

网盘路径和 pickcode 的一次播放由独立租约管理。租约键包含服务器、经核验的媒体用户、登录令牌摘要、用途、条目、媒体源和播放会话 ID。客户端 IP 和设备 ID 不参与键，播放器换网或每次 Range 重新生成设备 ID 都不会触发换链。

首个带 `Range` 的请求通过 `PlaybackInfo` 确认条目并把上游返回的 `PlaySessionId` 写进映渡流地址，再以 `fresh=false` 解析一次网盘直链。同一播放的后续请求只读取租约，不重复查询 `PlaybackInfo` 或解析器。并发首批请求由每个租约的异步门合并，取消中的解析也不会留下永久占位。

播放流量按固定 User-Agent 从映渡转发到网盘，并透传 `Range`、`If-Range`、`206` 和 `Content-Range`。播放器不会拿到 CDN 地址，因此暂停、拖动、重新连接或切换网络都无法绕过租约。CDN 返回 `401`、`403` 或 `404` 时，映渡把状态和响应交给播放器，不调用解析器换链。

`Sessions/Playing/Progress` 即使报告暂停也不释放租约。收到 `Sessions/Playing/Stopped` 后，映渡在处理上游请求和观影统计前释放匹配的租约，下一次播放才重新解析；显式播放会话只匹配同一 ID，缺少播放会话的旧客户端退回服务器、令牌和条目范围。24 小时没有请求的租约会被回收，避免崩溃或未上报停止的播放器永久占用内存。手动清空缓存也会清掉活动租约，应用新配置或进程重启会重建内存状态。

旧配置和面板 API 中的 `verify_redirect` 保留兼容但不再触发播放中验活或换链；租约创建后直接由代理请求并返回网盘结果。

公开入口影响 Emby 改写后的播放 URL 和上游重定向的回写。配置 `trusted_proxies` 后，代理按连接对端判断是否采用前置反代提供的可信头，并据此推导客户端 IP。旧 Emby 入口保留原有的转发头兼容行为。多线路和子路径部署见 [docs/docker.md](docs/docker.md)。

请求分流和对应集成用例见 [src/proxy.rs](src/proxy.rs)、[src/upstream.rs](src/upstream.rs)、[src/mapping.rs](src/mapping.rs) 和 [tests/proxy.rs](tests/proxy.rs)。

## 网盘解析与缓存

`provider` 全局选择 115 或光鸭，两套配置均可保留。`Proxy` 通过 `Resolver` 传入目标、播放器 User-Agent 和经核验的 `Viewer`。网盘主号定位源文件，个人账号负责接收转存并生成播放直链。网盘目标缺少个人绑定时返回 `403`，解析或转存失败时由代理报告网盘错误。

| 来源 | 个人绑定的身份键 | 换链过程 |
| --- | --- | --- |
| 115 | 上游地址与媒体用户 ID | `V115` 借助 `driver115` 定位主号文件及 pickcode。`Rapid115` 在个人目录中复用或创建秒传副本，再用个人 Cookie 换链。副本映射按主号、个人账号、目录和文件会话隔离。 |
| 光鸭 | 上游地址与经上游核验的媒体用户 ID | `GuangyaShared` 读取主号文件的大小、MD5 和 GCID，通过资源中心转存至个人目录，再用个人令牌换链。副本映射按绑定版本、源账号和文件会话保存。 |

播放会话键优先由媒体登录令牌派生。同一个登录令牌发出的探测、拖动和重连会复用该会话的副本，新令牌可独立换链。光鸭运行时每 10 分钟尝试刷新已配置的主号和个人令牌，请求遇到 `401` 时也可触发续期。主号的续期结果按配置凭据的种子存入 SQLite。个人绑定与光鸭服务地址和客户端 ID 关联，续期仅更新仍匹配的绑定版本。

网盘目录索引跨重启保留。首次访问某级目录时填充子项，缺失时按重列保护窗口更新，并短期记录不存在的路径。网盘来源或主号变化时切换目录索引作用域，旧请求的目录结果无法写入新的作用域。播放租约、普通 HTTP 直链、Emby `PlaybackInfo` 和 `.strm` 文件名索引属于进程内状态。普通 HTTP 直链仍受 User-Agent、绑定及突发请求共享上限约束。管理端按稳定条目 ID 清除相应直链；清空全部直链时同时清播放租约和有容量上限的 `PlaybackInfo` 缓存。重建目录索引则清理 SQLite 中的目录快照，供下次访问重新填充。

网盘边界见 [src/resolver.rs](src/resolver.rs)、[src/v115.rs](src/v115.rs)、[src/rapid115.rs](src/rapid115.rs) 和 [src/guangya.rs](src/guangya.rs)。

## 面板与数据归属

用户面板在 `/` 和 `/portal`，本地管理员登录在 `/admin/login`，控制台在 `/admin`。服务把面板会话保存在内存里，浏览器通过 HttpOnly 会话 Cookie 访问 `/api/portal/*` 和获准访问的 `/api/v1/*`。媒体用户通过选定上游登录，面板管理员权限取自该上游配置的 `portal_admins`。站点设置、网盘主号、直链缓存和日志使用本地管理员权限。媒体管理员在管理接口执行前由上游重新核验。网页登录密码以 Argon2id 哈希保存，脚本使用独立的 Bearer 令牌。令牌从本地管理员会话生成，数据库只保存其摘要。

| 存储位置 | 负责的数据 |
| --- | --- |
| SQLite | 站点设置、管理员凭据、媒体上游、公开线路、网盘主号、集成配置、网盘目录索引、个人网盘绑定、秒传映射、光鸭续期状态、媒体登录映射、观影及地区统计、收藏、求片、通知、账号规则与模板、自动化进度 |
| 进程内存 | 登录会话、扫码与选目录过程、播放和直链缓存、实时播放信息、SSE 日志缓冲 |

`Library` 持有共享的 Diesel SQLite 连接，打开时应用嵌入的迁移，并支持导入旧 JSON 文件索引。设置作为 JSON 保存在 SQLite 的 `settings` 表。持久化代码主要位于 `library` 和各领域的 `*_store` 模块，表定义由 `src/schema.rs` 与 `migrations/` 共同维护。个人光鸭绑定、观影和收藏按上游地址与媒体用户 ID 区分。

React 通过同一个 `frontend/src/main.jsx` 入口渲染初始化页面、用户面板和管理控制台。`frontend/build.mjs` 生成 `assets/app.js`，Rust 将 JS、CSS 和页面外壳嵌入二进制。会话校验、设置脱敏和业务权限在服务端 API 执行。

面板和存储入口见 [src/portal.rs](src/portal.rs)、[src/library.rs](src/library.rs)、[src/schema.rs](src/schema.rs)、[migrations/](migrations/) 和 [frontend/src/main.jsx](frontend/src/main.jsx)。

## 后台任务与运行状态

- **求片和入库确认。** `media_requests` 管理工单、同求和通知。`media_automation` 处理通过的工单，先查媒体上游，缺少内容时先在 MoviePilot 查找现有订阅，再提交缺少的订阅。远端 ID 在触发搜索前写入 SQLite，后续可重试搜索并继续轮询入库和下载状态。处理进度保存在 SQLite，用户可在面板查看工单结果。
- **追剧日历。** 独立任务分批同步收藏剧集的 TMDB 播出日期和上游入库状态。扫描进度和限流截止时间保存在 SQLite，TMDB 返回 `429` 后按 `Retry-After` 或默认等待时间续扫。用户端按北京时间和当前媒体库权限筛选。
- **观影与实时播放。** `watch` 处理代理收到的播放开始、进度与停止上报，经身份核验后更新观影记录。`playback` 优先读取上游会话并结合近期代理上报，缺少上游会话数据时使用近期上报。原始客户端 IP 只保存在实时状态中，持久化的地区统计保存本地 GeoIP 查询结果。
- **健康与日志。** `/api/v1/health` 向未登录请求返回基本运行状态。管理端可查看监听和索引等指标，通过 `/api/v1/logs` 订阅脱敏日志。终端日志级别可由 `RUST_LOG` 覆盖。

后台实现见 [src/media_automation.rs](src/media_automation.rs)、[src/automation_store.rs](src/automation_store.rs)、[src/watch.rs](src/watch.rs)、[src/playback.rs](src/playback.rs) 和 [src/logs.rs](src/logs.rs)。

## 变更验证

`tests/proxy.rs` 用本地上游和可替换的 `Resolver` 校验媒体请求、直链和兼容行为。`tests/portal_features.rs` 覆盖面板会话、公开线路、媒体权限、收藏、求片通知和观影统计。网盘、SQLite 与后台任务的细节由相应模块的单元测试覆盖。执行命令和前端产物要求见 [AGENTS.md](AGENTS.md)。
