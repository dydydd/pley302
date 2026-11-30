# pley302

给 Emby / Pley 用的 302 中转：媒体库的 `.strm` 指向 115，播放时由本服务把
`/videos/{id}/stream` 换成 115 边缘节点的直链，播放器直接吃 CDN，服务器不出流量。

Rust 写成，115 那一侧用 [`driver115`](https://github.com/dydydd/driver115)。
配置字段与旧版一致，旧的 `config.yaml` 可以直接用（不认识的字段会被忽略）。

## 它做什么

三件事，按顺序：

1. `POST /Items/{id}/PlaybackInfo`：照常问上游，然后把每个 MediaSource 的 `Path`、
   `DirectStreamUrl`、`DirectPlayUrl` 改成指向本服务的 `/videos/{id}/stream`，
   `Protocol=Http`、`IsRemote=true`。
2. `GET /videos|audio/{id}/stream[.ext]|original`、`GET /Items/{id}/Download`：
   取到源路径，映射成 115 的路径，换一个直链，回 302。
3. 其它请求原样转发，响应体流式回传。

另外两条自己的路由：`/d/<path>` 直接 302（给 `.strm` 用），`/r/<path>` 由本服务把字节转出来。

## 跑起来

```bash
cp config.example.yaml config.yaml   # 填 cookie、上游地址和路径映射
cargo run --release -- config.yaml   # 或者 PLEY302_CONFIG=config.yaml
```

systemd：`deploy/pley302.service`。

Docker：

```bash
docker compose up -d --build
# data/config.yaml 放配置，./media 挂媒体库（只读就够）
```

## 配置

见 [`config.example.yaml`](config.example.yaml)。两个要点：

`filepath_mapping` 一行一个 `a => b`，按最长前缀匹配。`b` 可以是 115 里的路径、
`pickcode:xxx`，或者一个 `https://` 地址（如 OpenList），后者直接 302 过去。

`library_roots` 是扫 `.strm` 的目录：上游的 PlaybackInfo 有时只给文件名，这里按名字
找回它指向的地址。

## 管理面板

`admin_port` 上的页面就是控制台：服务器增删改、115 cookie（带连通测试）、缓存参数、
直链缓存列表。保存写回同一份 YAML，然后按端口重建监听器——进程不退出，端口没变的
只是换了一份配置。

```text
GET  /                                     页面
GET  /api/v1/health
GET  /api/v1/settings                      除密钥之外的全部配置
POST /api/v1/settings                      写文件并生效
POST /api/v1/p115/test                     {"cookie": "…"} 或测试已保存的
GET  /api/v1/reverse/cache/url_cache        Authorization: Bearer <admin_token>
POST /api/v1/reverse/cache/clear_url_cache  {"key": "…"}
POST /api/v1/reverse/cache/clear_all_url_cache
```

cookie 不会回显：接口只给 `cookie_set` 和一段提示（`UID=…`、长度），只有输入新的才会
替换。`admin_token` 为空时接口对任何能连上的人开放，暴露端口前记得设置。

## 115 直链怎么来的

`driver115` 负责列目录、按路径找文件、换直链。换链这一步 115 有两个接口：网页接口
（普通 GET）和客户端接口（请求体用固定密钥的 RSA 封起来），后者在
[`driver115` 的 `cipher`](https://github.com/dydydd/driver115/blob/main/src/cipher.rs) 里。

直链绑定 User-Agent，且 115 对同一文件的并发开流有限制，所以缓存按
`(路径, UA, 设备)` 分开，突发请求的共享次数由 `url_share_limit` 控制。

## 测试

```bash
cargo test            # 映射、缓存、PlaybackInfo 改写、端到端 302
cargo clippy --all-targets
```

`examples/ls115.rs` 是排障用的：直接列 115 里某个目录的文件名和 pickcode。

```bash
cargo run --example ls115 -- config.yaml "/媒体库/电视剧"
```

## 许可

AGPL-3.0-only，见 [LICENSE](LICENSE)。
