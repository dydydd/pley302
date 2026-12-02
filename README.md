# pley302

一个给 Emby / Pley 用的 302 中转：媒体库的 `.strm` 指向 115，播放时由本服务把
`/videos/{id}/stream` 换成 115 边缘节点的直链，播放器直接吃 CDN，不走服务器流量。

用 Rust 写成，115 那一侧用 [`driver115`](https://github.com/dydydd/driver115)；管理面板
和配置文件与 Python 版一致，所以旧的 `config.yaml` 可以直接拿来用。

## 它做什么

三件事，按顺序：

1. `POST /Items/{id}/PlaybackInfo`：照常问上游，然后把每个 MediaSource 的 `Path`、
   `DirectStreamUrl`、`DirectPlayUrl` 改成指向本服务的 `/videos/{id}/stream`，
   `Protocol=Http`、`IsRemote=true`。
2. `GET /videos|audio/{id}/stream[.ext]|original`、`GET /Items/{id}/Download`：
   取到源路径，映射成 115 的路径，换一个直链，回 302。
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

emby_servers:
  - name: pley
    host: http://127.0.0.1:7539
    proxy_port: 8096
    switch: true
    filepath_mapping: /CloudNAS/CloudDrive/115open(dy) => /
    local_filepath: ""
    direct_path: ""
    library_roots: /root/media   # 扫这里的 .strm，按文件名还原路径
```

`filepath_mapping` 一行一个 `a => b`，按最长前缀匹配；`b` 可以是 115 里的路径、
`pickcode:xxx`，或者一个 `https://` 地址（如 OpenList），后者直接 302 过去。

## 用小号出播放直链

在管理面板「115 网盘」里保留主号 Cookie，填入小号 Cookie 和小号目录 ID，打开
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

在管理面板「115 网盘 → 按用户绑定 115」选择服务器，填写用户登录播放器时使用的用户名、该用户的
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

## 索引

115 那边的目录结构存在 SQLite 里，一行一个条目，树靠 `(parent, name)` 连起来：

```sql
CREATE TABLE nodes (            -- 目录树
  row INTEGER PRIMARY KEY,      -- 0 是根
  parent INTEGER NOT NULL,      -- 上一级目录的 row
  name TEXT NOT NULL,
  is_dir INTEGER NOT NULL,
  cid TEXT,                     -- 115 的 id：目录是 cid，文件是 fid
  pickcode TEXT,
  size INTEGER,
  seen_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX nodes_key ON nodes(parent, name);

CREATE TABLE listings (         -- 这个目录列过没有
  row INTEGER PRIMARY KEY,
  cid TEXT NOT NULL,
  listed_at INTEGER NOT NULL
);

CREATE TABLE absent (           -- 刚查过、确实没有的目录
  row INTEGER PRIMARY KEY,
  seen_at INTEGER NOT NULL
);
```

**没有过期时间**：行一旦写进去就一直用，`file_id_ttl` 默认 `0`。索引只在两种情况下更新：

1. **目录没列过** → 列一次（一次请求拿到整目录的子项，之后同目录的文件都不再问）。
2. **路径说没有 / 换链失败** → 把那一级目录重新列一次，用 115 的答案纠正树（新文件补进来，删掉的条目一起去掉），然后重试一次。真正不存在的路径会记在 `absent` 里，`relist_guard_seconds`（默认 30 秒）内不再重复列同一个目录。

所以一个路径的开销是一次性的：第一次 N 次列目录，之后每次都是几条索引读取（≈5 µs）。重启不影响，索引就在 `file_id_cache_file` 那个文件里。

`/api/v1/health` 里的 `counters` 能看出这些：`listings` 实际发出去的列目录请求、`listing_hits`/`index_hits` 命中、`mints` 换链次数、`url_hits` 直链缓存命中、`refreshes` 因为失败而重建索引的次数。

面板上「清空直链」只清内存里的链接；「重建索引」才清库。

## 管理面板

`admin_port` 上的页面就是控制台：服务器增删改、115 cookie（带连通测试）、缓存参数、
直链缓存列表。保存写回同一份 YAML，然后按端口重建监听器——端口没变的也只是换了一份
配置，进程不退出。

```text
GET  /                                     页面
GET  /api/v1/health
GET  /api/v1/settings                      除密钥之外的全部配置
POST /api/v1/settings                      写文件并生效
POST /api/v1/p115/test                     {"cookie": "…"} 或测试已保存的
GET  /api/v1/reverse/cache/url_cache        Authorization: Bearer <admin_token>
POST /api/v1/reverse/cache/clear_url_cache  {"key": "…"}
POST /api/v1/reverse/cache/clear_all_url_cache
POST /api/v1/reverse/cache/clear_index       忘掉索引，下次重新列目录
```

cookie 不会回显：接口只给 `cookie_set` 和一段提示（`UID=…`、长度），只有你输入新的才会
替换。`admin_token` 为空时接口对任何能连上的人开放，暴露端口前记得设置。

## 115 直链怎么来的

`driver115` 负责列目录（路径 → 文件 id、pickcode）和获取下载直链：

1. `GET https://webapi.115.com/files/download?pickcode=…`，能给出就用；
2. 否则 `POST https://proapi.115.com/app/chrome/downurl`，body 是
   表单参数为封包后的 `data`，封包由 `driver115` 处理。

直链绑定 User-Agent，且 115 对同一文件的并发开流有限制，所以缓存按
`(路径, UA, 设备)` 分开，突发请求共享次数由 `url_share_limit` 控制。

## 测试

```bash
cargo test        # 26 项：映射、缓存、封包（对官方客户端的已知向量）、PlaybackInfo 改写、端到端 302
cargo clippy --all-targets
```
