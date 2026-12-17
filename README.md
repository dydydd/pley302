# pley302

一个给 Emby / Pley 用的播放网关：媒体库的 `.strm` 指向 115，播放时由本服务换取
115 边缘节点直链并代为传输媒体字节。一次播放固定使用同一个直链，暂停、快进、
Range 请求和客户端换网都不会换链；收到 `Sessions/Playing/Stopped` 后才释放。

用 Rust 写成，115 那一侧用 [`driver115`](https://github.com/dydydd/driver115)；管理面板
和配置文件与 Python 版一致，所以旧的 `config.yaml` 可以直接拿来用。

## 它做什么

三件事，按顺序：

1. `POST /Items/{id}/PlaybackInfo`：照常问上游，然后把每个 MediaSource 的 `Path`、
   `DirectStreamUrl`、`DirectPlayUrl` 改成指向本服务的 `/videos/{id}/stream`，
   `Protocol=Http`、`IsRemote=true`。
2. `GET /videos|audio/{id}/stream[.ext]|original`、`GET /Items/{id}/Download`：
   取到源路径，映射成 115 的路径，为本次播放换一个直链，并由本服务转发媒体字节。
   同一用户、条目、媒体源和 `PlaySessionId` 在停止播放前始终复用该链接；CDN
   返回 `401`、`403` 或 `404` 时原样返回，不在播放中自动换链。
3. 其它请求原样转发（响应体流式回传）。

另外两条自己的路由：`/d/<path>` 直接 302（给外部路径直链用），`/r/<path>` 由本服务把字节转出来。

## 配置

```yaml
server:
  host: 0.0.0.0
  admin_port: 15896
  admin_token: "换成你的令牌"
  redirect_cache_ttl: 900      # /d/ 路径直链缓存多久
  file_id_ttl: 3600            # 115 路径 -> 文件 id 缓存多久
  file_id_cache_file: /opt/pley302/file_ids.json
  url_reuse_seconds: 60        # 刚换到的直链在这段时间内复用
  url_share_limit: 2           # 115 对同一文件的并发开流很敏感
  mediasources_cache_ttl: 3600
  rewrite_cors_js: true        # 修补网页播放器的 crossorigin
  verify_redirect: false       # 兼容旧配置，已停用，不会触发播放中换链
  prefetch: true               # PlaybackInfo 之后预热本次播放租约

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
    strm_link: true              # 读 .strm 里那一行地址；false 则 .strm 当普通路径
```

`filepath_mapping` 一行一个 `a => b`，按最长前缀匹配；`b` 可以是 115 里的路径、
`pickcode:xxx`，或者一个 `https://` 地址（如 OpenList），后者直接 302 过去。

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

面板上「清空直链」会同时清掉内存里的路径直链和播放租约；「重建索引」才清库。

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

`driver115` 负责列目录（路径 → 文件 id、pickcode）。取直链的那两个调用它还没包，
这里直接说：

1. `GET https://webapi.115.com/files/download?pickcode=…`，能给出就用；
2. 否则 `POST https://proapi.115.com/app/chrome/downurl`，body 是
   `{"data": base64(sealed(json))}`，封包算法见 `src/cipher.rs`（固定密钥的 RSA，
   与 115 官方客户端的做法一致，代码旁注了每一步）。

直链绑定 User-Agent，且 115 对同一文件的并发开流有限制，所以缓存按
`(路径, UA, 设备)` 分开，突发请求共享次数由 `url_share_limit` 控制。

## 测试

```bash
cargo test        # 26 项：映射、缓存、封包（对官方客户端的已知向量）、PlaybackInfo 改写、端到端 302
cargo clippy --all-targets
```
