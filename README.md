# pley302

一个给 Emby / Pley 用的 302 中转：媒体库的 `.strm` 指向 115 或光鸭网盘，播放时由
本服务把 `/videos/{id}/stream` 换成网盘直链，播放器直接吃 CDN，不走服务器流量。
两种网盘保留各自的配置，但同一时间只启用一个。

用 Rust 写成，115 那一侧用 [`driver115`](https://github.com/dydydd/driver115)，光鸭那一侧
按其 HTTP 接口实现（参考 [`guangyapan`](https://github.com/ChenyangGao/guangyapan)）；管理面板
和配置文件与 Python 版一致，所以旧的 `config.yaml` 可以直接拿来用。

## 它做什么

三件事，按顺序：

1. `POST /Items/{id}/PlaybackInfo`：照常问上游，然后把每个 MediaSource 的 `Path`、
   `DirectStreamUrl`、`DirectPlayUrl` 改成指向本服务的 `/videos/{id}/stream`，
   `Protocol=Http`、`IsRemote=true`。
2. `GET /videos|audio/{id}/stream[.ext]|original`、`GET /Items/{id}/Download`：
   取到源路径，映射成当前网盘的路径，换一个直链，回 302。
3. 其它请求原样转发（响应体流式回传）。

另外两条自己的路由：`/d/<path>` 直接 302（给 `.strm` 用），`/r/<path>` 由本服务把字节转出来。

## 配置

```yaml
server:
  host: 0.0.0.0
  admin_port: 15896
  admin_token: "换成你的令牌"
  redirect_cache_ttl: 900      # 直链缓存多久
  file_id_ttl: 3600            # 115 路径 -> 文件 id 缓存多久
  file_id_cache_file: /opt/pley302/file_ids.json
  url_reuse_seconds: 60        # 刚换到的直链在这段时间内复用
  url_share_limit: 2           # 115 对同一文件的并发开流很敏感
  mediasources_cache_ttl: 3600
  rewrite_cors_js: true        # 修补网页播放器的 crossorigin
  verify_redirect: false       # 回 302 前先 HEAD 一下直链
  prefetch: true               # PlaybackInfo 之后预热直链

p115:
  cookie: "UID=...; CID=...; SEID=...; KID=..."
  user_agent: "..."            # 换直链时用的 UA；播放器的 UA 逐请求透传
  api: web

provider: 115                  # 115 或 guangya，二选一

guangya:
  refresh_token: ""            # 光鸭刷新令牌，服务自动续期
  access_token: ""             # 可选，通常留空
  client_id: aMe-8VSlkrbQXpUR
  user_agent: "..."
  api: https://api.guangyapan.com
  account_api: https://account.guangyapan.com
  timeout: 20

emby_servers:
  - name: pley
    host: http://127.0.0.1:7539
    proxy_port: 8096
    switch: true
    filepath_mapping: /CloudNAS/CloudDrive/115open(dy) => /
    local_filepath: ""
    direct_path: ""
    library_roots: /root/media   # 扫这里的 .strm，按文件名还原路径
    strm_link: true              # 读 .strm 里那一行地址；false 则 .strm 当普通路径
```

`filepath_mapping` 一行一个 `a => b`，按最长前缀匹配；`b` 可以是当前网盘里的路径、
文件 ID，或者一个 `https://` 地址（如 OpenList），后者直接 302 过去。

## 光鸭网盘

在管理面板「网盘」页把「同一时间启用的网盘」切到「光鸭网盘」，填入 `refresh_token`
后保存并应用。切换来源时会清空旧网盘的目录索引，避免把 115 的文件 ID 当成光鸭文件 ID；
两边的账号配置都会保留，随时可以切回。

`refresh_token` 可以从已经登录光鸭的客户端或浏览器登录态取得，也可以用参考项目的
`GuangyaPanClient` 登录后导出。面板只显示令牌是否已配置，不会回显令牌内容。服务在
`access_token` 过期或接口返回 401 时自动刷新，并把轮换后的令牌写入 SQLite，重启后继续使用。

```bash
python -m pip install -U guangyapan
python -c 'from guangyapan import GuangyaPanClient; c = GuangyaPanClient(); c.login(); print(c.refresh_token)'
```

光鸭的路径解析与 115 共用同一套 `.strm` 和路径替换规则：

```yaml
provider: guangya

emby_servers:
  - name: pley
    host: http://127.0.0.1:7539
    proxy_port: 8096
    filepath_mapping: /CloudNAS/光鸭 => /
```

也可以直接把某个前缀映射到光鸭文件 ID，使用 `guangya:<fileId>`、`gyp:<fileId>` 或与
115 兼容的 `pickcode:<fileId>`。目录列表会记录 `fileId` 和 `gcid`；当
`get_res_download_url` 返回 143（需要 VOD 地址）时，服务会用 `gcid` 再请求
`get_vod_download_url`。

光鸭模式目前不启用 115 的「共用小号秒传」和「按用户绑定 115」；这两项配置会保留，
切回 115 后继续生效。

## 用小号出播放直链

在管理面板「网盘 → 115 网盘」里保留主号 Cookie，填入小号 Cookie 和小号目录 ID，打开
「播放时秒传到小号」并保存。使用配置文件也可以启用，在现有 `p115` 下增加：

```yaml
  rapid_upload:
    enabled: true
    cookie: "UID=...; CID=...; SEID=...; KID=..."
    target_cid: "0"
```

`target_cid` 是小号里已有的目录 ID，`0` 代表根目录。Emby 的路径映射仍然指向主号。
点播放时才请求秒传，成功后用小号的 pickcode 和播放器的 User-Agent 获取直链。
需要二次校验时，服务只读取主号文件指定的一段。秒传未命中或失败时，播放请求返回
502，响应会给出失败原因。

秒传文件在小号目录里以 `pley302-<文件标识哈希>.<原扩展名>` 命名。
主号与小号的 pickcode 对应关系存进 SQLite，重启后可继续复用。
也可以用 `/d/<主号路径>` 手动取链，响应的 `Location` 就是小号直链：

```bash
curl -sS -D - -o /dev/null -A '播放器的 User-Agent' \
  'http://127.0.0.1:8096/d/Movies/movie.mkv'
```

### 按 Emby/Pley 用户使用各自的 115

在管理面板「网盘 → 115 网盘 → 按用户绑定 115」选择服务器，填写用户登录播放器时使用的用户名、该用户的
115 Cookie 和目标目录 ID，再点「保存并应用」。昵称仅用于管理列表。
需要配置 `server.admin_token`。用户 Cookie 保存到配置文件，面板只显示掩码。

第一条绑定保存后，该反代端口进入按用户播放模式。上游需要支持 `GET /Users/Me`，
代理用播放请求的用户登录令牌确认身份，向上游获取该用户可访问的媒体源，然后秒传到该用户自己的 115。
未绑定的用户请求 115 播放会收到 403。此模式使用媒体条目的播放或下载路由，
例如 `/videos/<媒体 ID>/stream?api_key=<用户登录令牌>`。播放器打开的 302 直链按用户隔离。

Pley 的兼容接口会把显示昵称填在用户资料里。为验证真实登录用户名，Pley 用户需要通过当前代理完成
一次用户名密码登录。服务只保存验证后的用户名与上游账号的对应关系，之后该账号的登录令牌可以复用。
已按用户 ID 保存的绑定可在管理面板点「改绑用户名」，沿用原 Cookie 和目录。

配置文件中，在对应的 `emby_servers` 条目下加入：

```yaml
    user_115_by_name:
      "lin":
        name: "小林"
        cookie: "UID=...; CID=...; SEID=...; KID=..."
        target_cid: "0"
```

省略用户绑定配置使用共用设置。空对象 `{}` 保留按用户模式，等待添加绑定。

## 运行

```bash
cargo build --release
./target/release/pley302 /opt/pley302/config.yaml   # 或者 PLEY302_CONFIG=...
```

systemd 单元见 `deploy/pley302.service`。

## 用户面板与管理控制台

React 源码位于 `frontend/src/`，Rust 构建直接嵌入仓库中的 `assets/app.js` 和样式，无需安装 Node.js。
修改 React 源码后，使用 Node.js 24 和 pnpm 11 执行以下命令，并提交重新生成的 `assets/app.js`。

```bash
pnpm --dir frontend install --frozen-lockfile
pnpm --dir frontend run build
```

- 管理端口上的 `/` 和 `/portal` 使用同一个登录表单。媒体用户选择已启用的 Emby、Jellyfin 或 Pley 服务器，用自己的用户名和密码登录。本地管理员选择「本地账号」，填写 `server.admin_username`（默认 `admin`），密码为 `server.admin_token`。
- 管理员在「服务器 → 编辑」的「面板管理员用户名」里按行授权媒体账号，也可以配置 `emby_servers[].portal_admins`。用户名需与该服务器上的账号大小写一致。管理权限按服务器配置，授权后进入 `/admin` 并可切换回用户面板。
- 115 模式下，用户在「115 账号」里选择登录端，支持网页、手机和平板、桌面客户端、小程序和电视端，默认使用 115 网页版。用 115 App 扫码确认后，可以按名称浏览并选择自己的网盘目录。已绑定的用户可以直接更换目录。Cookie 只保存在服务端，播放时优先使用扫码绑定的账号，公共小号配置继续服务其他用户。主号仍提供秒传片源。光鸭模式下该入口隐藏。
- 「观影记录」汇总经此代理上报的播放事件。观看时长根据播放进度和经过时间累计，暂停和向前拖进度不会把整段跳跃计入。历史从启用后开始记录。
- 「求片」提供 TMDB 趋势、电影、电视剧和搜索。管理员在「设置 → 访问与求片」填入 TMDB API 读取令牌，或设置 `PLEY302_TMDB_TOKEN`。用户可以查看自己的求片状态，管理员在「求片管理」填写处理结果和说明。
- 「观影统计」展示全站数据，「实时日志」使用 SSE 推送最近日志与新事件。反代管理端口时保留 SSE 流式响应并关闭响应缓冲。

`server.file_id_cache_file` 指向包含个人绑定和记录的数据库，备份时保留该文件。若改用新路径，服务会打开新数据库。

## 索引

目录索引、个人 115 绑定、光鸭令牌、观影和求片保存在同一个 SQLite 文件。Rust 使用 Diesel 查询，
建表和升级脚本放在 `migrations/`，进程启动时自动执行待应用的迁移。原有 SQLite 索引和秒传映射可以原地升级。
索引会记录当前启用的网盘；从 115 切到光鸭或反向切换时会清空旧索引再重建，两边的文件 ID 不会混用。

**没有过期时间**：行一旦写进去就一直用，`file_id_ttl` 默认 `0`。索引只在两种情况下更新：

1. **目录没列过** → 列一次（一次请求拿到整目录的子项，之后同目录的文件都不再问）。
2. **路径说没有 / 换链失败** → 把那一级目录重新列一次，用 115 的答案纠正树（新文件补进来，删掉的条目一起去掉），然后重试一次。真正不存在的路径会记在 `absent` 里，`relist_guard_seconds`（默认 30 秒）内不再重复列同一个目录。

所以一个路径的开销是一次性的：第一次 N 次列目录，之后每次都是几条索引读取（≈5 µs）。重启不影响，索引就在 `file_id_cache_file` 那个文件里。

`/api/v1/health` 里的 `counters` 能看出这些：`listings` 实际发出去的列目录请求、`listing_hits`/`index_hits` 命中、`mints` 换链次数、`url_hits` 直链缓存命中、`refreshes` 因为失败而重建索引的次数。

面板上「清空直链」只清内存里的链接；「重建索引」才清库。

## 管理面板

`admin_port` 上的页面就是控制台：服务器增删改、网盘选择、115 cookie / 光鸭令牌（带连通测试）、缓存参数、
直链缓存列表。保存写回同一份 YAML，然后按端口重建监听器——端口没变的也只是换了一份
配置，进程不退出。

```text
GET  /                                     共用登录页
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

cookie 不会回显：接口只给 `cookie_set` 和一段提示（`UID=…`、长度），只有你输入新的才会
替换。首次使用本地管理员时，在配置文件中设置 `server.admin_token`。脚本调用管理 API 时仍可使用 `Authorization: Bearer <admin_token>`。

## 115 直链怎么来的

`driver115` 负责列目录（路径 → 文件 id、pickcode）和获取下载直链：

1. `GET https://webapi.115.com/files/download?pickcode=…`，能给出就用；
2. 否则 `POST https://proapi.115.com/app/chrome/downurl`，body 是
   表单参数为封包后的 `data`，封包由 `driver115` 处理。

直链绑定 User-Agent，且 115 对同一文件的并发开流有限制，所以缓存按
`(路径, UA, 设备)` 分开，突发请求共享次数由 `url_share_limit` 控制。

## 光鸭直链怎么来的

1. `POST https://api.guangyapan.com/userres/v1/file/get_file_list` 按 `parentId` 分页列目录，
   把 `fileId`、`fileName`、`resType`（2 为目录）和 `gcid` 存进同一份 SQLite 索引。
2. 播放时 `POST https://api.guangyapan.com/userres/v1/get_res_download_url`，请求体
   `{"fileId": "…"}`，取响应里的 `data.signedURL`。
3. 如果返回码为 143，改用 `POST …/userres/v1/file/get_vod_download_url`，请求体带上
   `fileId` 和 `gcid`，再取 `signedURL`。
4. 遇到 401 时用 `refresh_token` 请求 `https://account.guangyapan.com/v1/auth/token`
   换取新的访问令牌，并持久化轮换后的令牌。

## 测试

```bash
cargo test --all-targets
cargo clippy --all-targets
```
