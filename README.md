# 映渡 Yingdu

映渡是面向 Emby 和 Jellyfin 的播放网关与用户面板。播放命中网盘路径映射时，映渡核验媒体访问权限并生成直链，
播放器随后直连网盘。播放源可选 115 或光鸭网盘，同一时间启用一个，另一份配置会保留。
用户面板还提供观影历史、收藏、求片和追剧日历。

项目源码和镜像工作流维护在 `yingdu` 分支。后端使用 Rust，通过 `driver115` 接入 115，光鸭按其 HTTP 接口接入，
并兼容旧版配置和 SQLite 数据。

## Docker 快速开始

GHCR 镜像支持 `linux/amd64` 和 `linux/arm64`。`yingdu` 分支的构建通过检查后发布 `latest`，同时更新现有的
`preview` 标签。固定版本可使用 `sha-<完整提交 ID>` 标签。[镜像版本](https://github.com/users/dydydd/packages/container/package/yingdu)

准备数据目录并启动容器。下面的命令映射管理端口 `15896` 和首台媒体服务器默认使用的反代端口 `8096`。

```bash
mkdir -p data
docker pull ghcr.io/dydydd/yingdu:latest
docker run -d --name yingdu --restart unless-stopped \
  -p 15896:15896 -p 8096:8096 \
  -v "$PWD/data:/data" \
  ghcr.io/dydydd/yingdu:latest
docker logs yingdu
```

首次启动会在 `data/` 生成 `config.yaml` 和 `library.sqlite3`，并在启动日志输出初始管理员账号和随机密码。
打开 `http://<部署主机>:15896/admin/login` 登录，在「服务器」添加容器可访问的 Emby 或 Jellyfin，然后保存并应用。
管理密码、网盘凭据、TMDB 和 MoviePilot 等配置都可以在后台填写，保存后自动写回配置文件。

Compose 启动、同机访问上游、端口映射和升级步骤见 [Docker 部署指南](docs/docker.md)。

## 发布播放线路

在后台「播放线路 → 添加线路」填写线路名称、播放器使用的完整地址，以及对应的 Emby 或 Jellyfin 服务器。
同一台服务器可以发布多个域名或子路径，这些入口可以转发到同一个映渡代理端口。用户面板只显示管理员公开的地址，
卡片状态表示对应媒体上游的连通情况。

旧配置中显式填写的 `public_address` 会作为一条线路显示。第一次在后台编辑该服务器的线路时，会写入新的
`playback_lines` 列表。前置反代的域名、转发头和子路径设置见 [Docker 部署指南的播放线路一节](docs/docker.md#发布多个播放入口)。

## 它做什么

按请求类型处理：

1. Emby 的 `POST /Items/{id}/PlaybackInfo`：照常问上游，然后把每个 MediaSource 的 `Path`、
   `DirectStreamUrl`、`DirectPlayUrl` 改成指向本服务的 `/videos/{id}/stream`，
   `Protocol=Http`、`IsRemote=true`。
2. `GET /videos|audio/{id}/stream[.ext]|original`、`GET /Items/{id}/Download`：
   取到源路径，映射成当前网盘的路径，换一个直链，回 302。
3. Jellyfin 保留原生 `PlaybackInfo`、会话 ID、字幕和转码决定。只有命中配置的直放或下载才由映渡接管。普通本地媒体、转码、字幕和 WebSocket 交给 Jellyfin。
4. 其它请求转发给上游，响应体流式回传。

映渡还提供 `/d/<path>` 直链和 `/r/<path>` 字节中转。115 模式下播放需要通过媒体条目校验个人账号。

## 配置文件示例

日常配置直接在后台保存。已有的配置文件仍可用于启动，也可以用文件进行自动化部署。下面的路径以直接运行映渡为例，
容器内的路径和上游地址见 [Docker 部署指南](docs/docker.md)。

```yaml
server:
  host: 0.0.0.0
  admin_port: 15896
  admin_token: "换成你的令牌"
  redirect_cache_ttl: 900      # 直链缓存多久
  file_id_ttl: 0               # 0 表示目录索引长期保留
  file_id_cache_file: /opt/yingdu/library.sqlite3
  url_reuse_seconds: 60        # 刚换到的直链在这段时间内复用
  url_share_limit: 2           # 115 对同一文件的并发开流很敏感
  mediasources_cache_ttl: 3600
  rewrite_cors_js: true        # 修补网页播放器的 crossorigin
  verify_redirect: false       # 回 302 前先 HEAD 一下直链

p115:
  cookie: "UID=...; CID=...; SEID=...; KID=..."
  user_agent: "..."            # 换直链时用的 UA；播放器的 UA 逐请求透传

provider: 115                  # 115 或 guangya，二选一

guangya:
  refresh_token: ""            # 光鸭刷新令牌，服务自动续期
  access_token: ""             # 可选，通常留空
  client_id: aMe-8VSlkrbQXpUR
  user_agent: "..."
  api: https://api.guangyapan.com
  account_api: https://account.guangyapan.com
  timeout: 20

media_servers:
  - name: Emby
    kind: emby
    host: http://127.0.0.1:7539
    proxy_port: 8096
    switch: true
    playback_lines:
      - name: 主线路
        address: https://media.example.com
      - name: 备用线路
        address: https://backup.example.com
    filepath_mapping: /CloudNAS/CloudDrive/115open/emby => /emby
    local_filepath: ""
    direct_path: ""
    library_roots: /root/media   # 扫这里的 .strm，按文件名还原路径
    strm_link: true              # 读 .strm 里那一行地址；false 则 .strm 当普通路径
  - name: Jellyfin
    kind: jellyfin
    host: http://127.0.0.1:8097/jellyfin    # 保留 Jellyfin 设置的基础 URL，可省略子路径
    proxy_port: 8098
    switch: true
    filepath_mapping: /mnt/cloud/115 => /emby
```

`filepath_mapping` 一行一个 `a => b`，按最长前缀匹配。`a` 取上游 `PlaybackInfo` 返回的媒体源路径前缀，`b` 可以是当前网盘里的路径、
`pickcode:xxx`，或者一个 `https://` 地址（如 OpenList），后者直接 302 过去。

## 使用个人 115 播放

在管理控制台「网盘」把来源选为 115，配置提供片源的 115 主号 Cookie，并把 Emby 或 Jellyfin 媒体路径映射到主号目录。
每位用户进入用户面板「我的」，用 115 App 扫码绑定自己的账号并选择播放目录。
切换目录时，从同一页重新选择即可。个人 Cookie 和目录保存在服务端 SQLite。

播放时，代理向上游核验媒体用户身份和条目访问权限，用秒传把影片放入用户自己的 115 目录，
再从该账号生成 302 直链。未绑定的用户请求 115 播放会收到 403。通过 `/d/` 或 `/r/` 按路径直接请求 115 文件也会收到 403。
秒传文件命名为 `pley302-<文件标识哈希>.<原扩展名>`。秒传关系保存在 SQLite，重启后可以复用。
对于不支持 `GET /Users/Me` 的 Emby，请在播放器里通过当前代理重新登录一次，以便代理在播放时用 `/Users/{Id}` 核验令牌。

从旧版升级时，已由用户扫码绑定的账号可继续使用。旧配置里的
`p115.rapid_upload`、`user_115` 和 `user_115_by_name` 会被忽略，原先使用共用或管理员分配账号的用户需扫码绑定。

## 从源码运行

```bash
cargo build --locked --release
./target/release/yingdu /opt/yingdu/config.yaml   # 或者 YINGDU_CONFIG=...
```

systemd 单元见 [`deploy/yingdu.service`](deploy/yingdu.service)。
配置文件不存在时，源码运行方式也会生成初始密码，并在启动终端输出。systemd 可用 `journalctl -u yingdu` 查看首次启动的日志。
若首次启动时默认管理端口已被占用，可通过 `YINGDU_ADMIN_PORT` 指定初始化端口。后续从后台「设置」修改。

## 从 pley302 升级

- 直接使用旧配置和原数据库路径。旧的 `emby_servers`、`PLEY302_CONFIG`、`PLEY302_TMDB_TOKEN` 仍可读取，新配置使用 `media_servers` 和 `YINGDU_*`。Docker 沿用原 `/data` 挂载。
- 缺少 `kind` 的旧线路默认按 Emby 处理。旧配置中名为 `pley` 或明确标记为 `kind: pley` 的线路保留在后台并停用。若给 Pley 线路起过其他名字，请在后台改用 Emby 或 Jellyfin 的上游地址。映渡会拒绝旧 Pley 登录令牌。
- 保留既有 Emby 上游地址和 SQLite 文件即可沿用用户数据。若更换 systemd 安装目录，请让相对数据库路径继续指向原文件，或在 `server.file_id_cache_file` 填原数据库的绝对路径。迁移到另一台上游时，每台服务的用户 ID 和数据分别管理。
- Jellyfin 使用独立的反代端口，先在「服务器」选择 Jellyfin，再填写上游地址。上游启用了基础 URL 时，地址保留 `/jellyfin` 等子路径。前置反代需要支持 WebSocket。如需 Jellyfin 识别客户端真实 IP，在 Jellyfin 的 Known Proxies 中添加映渡的连接 IP。

## 用户面板与管理控制台

React 源码位于 `frontend/src/`，Rust 构建直接嵌入仓库中的 `assets/app.js` 和样式，无需安装 Node.js。
修改 React 源码后，使用 Node.js 24 和 pnpm 11 执行以下命令，并提交重新生成的 `assets/app.js`。

```bash
pnpm --dir frontend install --frozen-lockfile
pnpm --dir frontend run build
```

- 媒体用户通过 `/` 或 `/portal` 用 Emby 或 Jellyfin 账号登录。只有一个启用的媒体服务器时，登录页直接使用该服务器。本地管理员通过 `/admin/login` 登录，用户名为 `server.admin_username`（默认 `admin`），密码为 `server.admin_token`。
- 管理员在「服务器 → 编辑」的「面板管理员用户名」里按行授权媒体账号，也可以配置 `media_servers[].portal_admins`。用户名需与该服务器上的账号大小写一致。管理权限按服务器配置，授权后进入 `/admin` 并可切换回用户面板。
- 「观影记录」汇总经此代理上报的播放事件。观看时长根据播放进度和经过时间累计，暂停和向前拖进度不会把整段跳跃计入。历史从启用后开始记录。
- 「求片」提供 TMDB 趋势、电影、电视剧和搜索。管理员在「设置 → 访问与求片」填入 TMDB v3 API Key 或 API 读取令牌，也可以设置 `YINGDU_TMDB_TOKEN`。用户可以查看自己的求片状态，管理员在「求片管理」填写处理结果和说明。
- 首页按登录账号的媒体库权限读取电影、剧集收录数和最近入库海报。点海报查看影片详情、TMDB 资料及在库状态。收藏保存在本地 SQLite，可在「我的收藏」按类型浏览。
- 媒体库、发现片单、播放线路和观影统计在当前登录页面内缓存，返回页面或切回浏览器标签时会后台刷新过期数据。
- 全站求片列表可加入进行中的工单。同片提交会加入现有工单，管理端可按支持人数排序。审核、入库及驳回通知会送达发起人与支持者。管理员可在「全站公告」发布站内公告。
- 「观影统计」展示全站数据，「实时日志」通过 SSE 推送最近 1,000 条服务日志，默认显示全部级别，并提供级别标签及详细视图。日志明细包含时间、来源、代码位置和脱敏字段。`RUST_LOG` 控制终端输出级别。反代管理端口时保留 SSE 流式响应并关闭响应缓冲。

`server.file_id_cache_file` 指向包含个人绑定和记录的数据库，备份时保留该文件。若改用新路径，服务会打开新数据库。

## 求片订阅与追剧日历

1. 本地管理员在「服务器 → 编辑」为参与同步的媒体服务器填入管理 API Key，在「设置 → 访问与求片」配置 TMDB。
2. 在「设置 → MoviePilot」填写 MoviePilot v3 地址及其 `API_TOKEN`，保存后可通过顶栏「网络」检测 MoviePilot 连接。MoviePilot 需要配置下载器、资源来源，并接入对应的媒体库。
3. 用户在「求片」搜索 TMDB 并提交，管理员在「求片管理」审批。影片在库时直接完成，否则交给 MoviePilot 创建订阅并搜索。电影按 TMDB ID 核实。剧集求片覆盖审核后首次检查时，最近已播季中 TMDB 已标注播出的单集。求片人和同求用户可在「求片」查看对应任务的 MoviePilot 下载进度、上传和下载速度以及剩余时间。核实入库后，工单自动完成并通知发起人及同求用户。升级前已通过的工单可以在管理端重新保存为「已通过」以进入队列。
4. 用户端「追剧日历」按北京时间切换周次，只显示已加入「我的收藏」且仍有权访问的连载剧。单集卡片使用剧集海报，状态区分待播、今日播出、未入库和已入库。

追剧日历的播出安排和入库状态保存在 SQLite 里。后台每批扫描最多 4 部剧，逐部处理。自动化的 TMDB 请求串行发出，每次发起至少间隔 1 秒，批次之间至少间隔 45 秒，完成一轮后默认每 6 小时更新。遇到 TMDB 429 时保留扫描位置，尊重 `Retry-After`，无可用等待时间时暂停 2 分钟。冷却到期后会继续同步日历。已提交的求片由独立任务继续轮询媒体服务器。

## 管理媒体账号

用本地管理员登录后，在「服务器 → 编辑」填写上游管理 API Key，再点「保存并应用」。前往「用户管理」按媒体服务器操作。
支持 Emby 和 Jellyfin。开户和媒体库权限会直接写入上游，修改权限时保留该账号的其他上游策略。
可注册账号、设置或续期到期时间。开户模板可保存常用的有效天数、媒体库、远程访问、播放、下载、转码、转封装、并发路数和远程流媒体码率。
也可以从现有普通用户复制媒体库和这些权限，再按需调整。并发、码率和转码设置由上游媒体服务执行。
「用户管理」的账号列表可按个人 115 绑定状态筛选，并显示每位用户的播放目录。
管理员账号的权限由上游维护。开户模板只保存规则，密码由管理员在开户时填写。

到期后，账号无法通过映渡 登录或发起新播放，已有用户面板会话也会在后续请求中失效。
直接连接上游的账号访问和已经下发的 CDN 直链由对应服务处理。
播放计数每 15 秒刷新。配置了管理密钥时使用上游会话，其余情况统计代理最近 2 分钟收到的播放上报。
暂停会话不计入。播放器 UA 规则按服务器配置，可逐条添加和移除，按忽略大小写的片段匹配，先检查拦截列表。
允许列表留空时，未命中拦截的 UA 可继续播放。规则适用于新的代理播放请求。

新保存的管理密钥写入对应服务器的 `management_api_key` 字段，在面板中仅显示配置状态。已有 SQLite 密钥可继续使用。
到期时间、UA 规则和开户模板保存在 `server.file_id_cache_file` 指向的 SQLite 中。

### 实时播放

在「用户管理 → 实时播放」按服务器查看当前播放与暂停会话。卡片每 15 秒刷新，显示账号、影片、设备、播放位置、总时长、播放方式和客户端 IP。并发数只统计播放中的会话。优先读上游媒体服务器会话，相同用户、设备与条目有近期代理上报时采用代理看到的 IP。上游会话不可用时，回退到代理最近 2 分钟收到的播放事件。

在「设置 → 播放地区」填写服务器上的 City 或 Country `.mmdb` 文件路径，也可配置 `server.geoip_database`。支持 [DB-IP City Lite](https://db-ip.com/db/download/ip-to-city-lite) 和 MaxMind GeoLite2。地区在本地查询，内网 IP 显示「内网」。代理采集的 IP 只保存在实时内存中，观影历史不保存 IP。更换相同路径下的数据库文件后重启服务即可更新数据。

代理前还有 Nginx 等网关时，可把网关连接到映渡 时使用的 IP 添加到 `server.trusted_proxies`，并让网关追加真实连接地址到 `X-Forwarded-For`。直接连接时使用 TCP 对端 IP。

### 观影统计图表

用户在「观影历史」看自己的观看热力图、播放趋势和媒体类型分布。管理员在「观影统计」可按时间范围和用户查看相同图表。统计覆盖近 7、30 或 90 天，按北京时间的开播日期计入。

本地管理员还可查看全站地区热力图。它使用代理收集的已认证播放上报和本地 GeoIP 数据，按国家及省州统计去重用户与播放次数。仅记录会话首次解析到的国家和省州，原始 IP 不写入观影记录。既有历史仍可用于观看图表，无法定位的记录计入「地区未知」。底图来自 [Natural Earth](https://www.naturalearthdata.com/about/terms-of-use/)。

## 索引

目录索引、个人 115 绑定、观影、收藏、求片和站内通知保存在同一个 SQLite 文件。Rust 使用 Diesel 查询，
建表和升级脚本放在 `migrations/`，进程启动时自动执行待应用的迁移。原有 SQLite 索引和秒传映射可以原地升级。

**没有过期时间**：行一旦写进去就一直用，`file_id_ttl` 默认 `0`。索引只在两种情况下更新：

1. **目录没列过** → 列一次（一次请求拿到整目录的子项，之后同目录的文件都不再问）。
2. **已列出的目录找不到路径** → 把那一级目录重新列一次，用 115 的答案纠正树（新文件补进来，删掉的条目一起去掉），然后重试一次。真正不存在的路径会记在 `absent` 里，`relist_guard_seconds`（默认 30 秒）内不再重复列同一个目录。

所以一个路径的开销是一次性的：第一次 N 次列目录，之后每次都是几条索引读取（≈5 µs）。重启不影响，索引就在 `file_id_cache_file` 那个文件里。

`/api/v1/health` 里的 `counters` 能看出这些：`listings` 实际发出去的列目录请求、`listing_hits`/`index_hits` 命中、`mints` 换链次数、`url_hits` 直链缓存命中、`refreshes` 因为失败而重建索引的次数。

面板上「清空直链」只清内存里的链接；「重建索引」才清库。

## 管理面板

管理后台支持服务器、播放线路、115 / 光鸭网盘、媒体账号和缓存等配置。点击「保存并应用」会写回 YAML，
并重新加载媒体代理监听。后台监听地址、管理端口和终端日志级别的变更在服务重启后生效。

```text
GET  /                                     媒体用户登录
GET  /admin/login                          本地管理员登录
GET  /admin                                管理控制台
GET  /api/v1/health                        未登录时只返回基本运行状态
GET  /api/v1/settings                      除密钥之外的全部配置
POST /api/v1/settings                      写文件并生效
POST /api/v1/p115/test                     {"cookie": "…"} 或测试已保存的
POST /api/v1/guangya/test                  {"refresh_token": "…"} 或测试已保存的
GET  /api/v1/reverse/cache/url_cache        Authorization: Bearer <admin_token>
POST /api/v1/reverse/cache/clear_url_cache  {"key": "…"}
POST /api/v1/reverse/cache/clear_all_url_cache
POST /api/v1/reverse/cache/clear_index       忘掉索引，下次重新列目录
```

115 Cookie 和光鸭令牌在接口中只以 `*_set` 与脱敏提示展示。填入新值并保存即可更新。
脚本调用管理 API 时可使用 `Authorization: Bearer <admin_token>`。

## 115 直链怎么来的

`driver115` 负责列目录（路径 → 文件 id、pickcode）和获取下载直链：

1. `GET https://webapi.115.com/files/download?pickcode=…`，能给出就用；
2. 否则用 `POST https://proapi.115.com/app/chrome/downurl`，由 `driver115` 处理表单参数 `data` 的封包。

115 直链缓存按媒体目标、User-Agent 和用户的 115 绑定分开。突发请求的直链共享次数由 `url_share_limit` 控制。

## 测试

```bash
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
```
