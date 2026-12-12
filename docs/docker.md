# 用 Docker 部署映渡

映渡默认把站点设置和业务数据保存在容器的 `/data/library.sqlite3`。
首次启动时在网页创建管理员，之后在管理后台配置媒体服务器和网盘。

## 使用 Docker Compose

在部署目录保存以下内容为 `compose.yaml`。镜像也可用 `docker run` 启动，见 [README 的快速开始](../README.md#docker-快速开始)。

```yaml
services:
  yingdu:
    image: ghcr.io/dydydd/yingdu:latest
    restart: unless-stopped
    ports:
      - "15896:15896"
      - "8096:8096"
    volumes:
      - ./data:/data
```

```bash
mkdir -p data
docker compose up -d
docker compose logs yingdu
```

1. 打开 `http://<部署主机>:15896/setup`，输入启动日志里的初始化码并创建管理员，然后登录。
2. 在「服务器 → 添加服务器」选择 Emby 或 Jellyfin，填写容器可访问的上游地址，并将映渡的反代端口设为 `8096`。Jellyfin 开启了基础 URL 时，上游地址保留该路径，例如 `http://jellyfin:8096/jellyfin`。
3. 点击「保存并应用」。按需要在「115 网盘」填写主号 Cookie，在「设置」填写 TMDB 和 MoviePilot 等配置。

用仓库里的 [`compose.yaml`](../compose.yaml) 从源码构建时，在仓库根目录运行 `docker compose up -d --build yingdu`。
这份配置同时把 `./media` 只读挂载到 `/media`，可以在服务器配置里指定 `/media` 下的 STRM 库目录。

## 容器如何访问上游

| 上游位置 | 「上游地址」示例 |
| --- | --- |
| 与映渡同一个 Docker 网络 | `http://jellyfin:8096`，其中 `jellyfin` 是该网络上的服务名 |
| Docker 宿主机 | `http://host.docker.internal:8096` |
| 局域网内另一台机器 | `http://192.168.1.20:8096` |

上游装在宿主机时，`127.0.0.1` 在容器内指向映渡容器自身。Docker Desktop 会提供 `host.docker.internal`。
Linux Docker Engine 可用 `docker run --add-host=host.docker.internal:host-gateway`，或在 Compose 的 `yingdu` 服务下添加以下配置。
上游需监听容器可访问的宿主机地址。 [Docker Desktop 网络说明](https://docs.docker.com/desktop/features/networking/networking-how-tos/)、[Docker Compose 网络说明](https://docs.docker.com/compose/how-tos/networking/)

```yaml
extra_hosts:
  - "host.docker.internal:host-gateway"
```

## 端口映射

- `15896:15896` 对应管理后台和用户面板。
- `8096:8096` 对应映渡为媒体服务器开的代理监听端口。为另一台媒体服务器分配容器端口 `8098` 时，同步添加 `8098:8098`。 [Docker 端口发布说明](https://docs.docker.com/reference/cli/docker/container/run/#publish)
- 宿主机端口被占用时可以只改映射左侧。例如 `15900:15896` 会让面板从宿主机 `15900` 访问。若在后台修改了映渡的管理监听端口，则更新映射右侧并重新创建容器。 [Docker Compose 启动与重建说明](https://docs.docker.com/reference/cli/docker/compose/up/)

## 发布多个播放入口

可以让多个公网地址都转发到同一个映渡反代端口。例如下面两条线路都选中同一台媒体服务器。

| 在后台发布的地址 | 前置反代的目标 |
| --- | --- |
| `https://media.example.com` | Docker 宿主机的 `8096` |
| `https://backup.example.com` | 同一个 `8096` |

先在前置反代配置域名和转发，再到映渡后台「播放线路 → 添加线路」填写完整接入地址、选择服务器并勾选「向用户公开」。如果前置反代和映渡位于同一 Docker 网络，转发目标也可以使用 `http://yingdu:8096`。

转发时保留客户端使用的 `Host`。若前置反代提供 `X-Forwarded-Host`、`X-Forwarded-Proto` 或客户端 IP `X-Forwarded-For`，在「设置 → 监听与反代」填写该反代连接映渡时的 IP。多条线路共用一个域名但路径不同，保留原始路径，或在剥离子路径时发送相应的 `X-Forwarded-Prefix`。Jellyfin 线路需要转发 WebSocket。 [Jellyfin 反代说明](https://jellyfin.org/docs/general/post-install/networking/reverse-proxy/)

## 持久化和升级

`./data:/data` 应保持可写。升级前备份整个数据目录，容器重建时沿用原挂载和端口。若通过 `YINGDU_DATABASE` 指定了其他 SQLite 路径，保留对应的可写挂载。

使用发布镜像的 Compose 部署可执行以下命令升级。通过 `docker run` 部署时，拉取新镜像并用原来的挂载与端口重新创建容器。 [Docker Compose 拉取镜像说明](https://docs.docker.com/reference/cli/docker/compose/pull/)

```bash
docker compose pull yingdu
docker compose up -d yingdu
```

从 pley302 升级时，首次启动会将 `/data/config.yaml` 导入旧 SQLite。确认设置和业务数据都已保留后，可移走 YAML。如果旧数据库位于其他位置，先将 `YINGDU_DATABASE` 指向原文件。迁移后的 `public_address` 会显示在后台线路页。
