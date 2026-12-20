# Nuo Server (傩)

[English](README.md) | [简体中文](README-zh.md)

> 项目名 **Nuo** 取自拼音「**傩**」。傩是中国传统驱灾的祭祀，后被认为沟通神灵的仪式。按照传统傩的流程，祭司需要戴上傩面，根据傩面的形象而传达意图。当前项目的灵感来自于此：通过 harness 工程使用不同的身份与智能沟通。

**Nuo Server** 负责守护进程、运行时组装、持久化、插件宿主与服务生命周期。[`nuo-lib`](https://github.com/runnuo/nuo-lib) 提供 SDK、宿主基础能力、模型协议适配器和 Wire 契约。

## 生态仓库

- **[nuo](https://github.com/runnuo/nuo)**：纯文档组织门面。
- **nuo-agent** 负责执行流程和授权检查。
- **[nuo-lib](https://github.com/runnuo/nuo-lib)**：共享 Rust 库。
- **[nuo-server](https://github.com/runnuo/nuo-server)**（本仓库）：无头 daemon 宿主。
- **[nuo-cli](https://github.com/runnuo/nuo-cli)**：独立终端客户端（CLI + TUI）。
- **[nuo-desktop](https://github.com/runnuo/nuo-desktop)**：原生桌面宿主。
- 插件按包独立建仓，包括 `nuo-provider-<id>`、`nuo-tool-<id>` 和 `nuo-role-<id>`。

## 本仓库职责

- `nuo-model-routing` 负责凭据存储、OAuth、模型目录发现和通道选择。
- `nuo-server` 前台 daemon 二进制与命令分发（`run`、`plugin ...`、`service ...`）。
- Linux systemd 用户单元渲染、socket activation 捕获、日志/tracing 初始化。
- 将插件 authoring / check / pack / install 分发到 `nuo-plugin-host`。
- 验证并打包配套的 Server 与 CLI，详见[部署手册](deploy/README.md)。

## 升级提示

路由偏好和用量计费以当前 SQLite 记录为准。服务端不再读取或删除 `route_settings.json` 和 `connection_usage.json`，也不再从旧模型目录缓存提取偏好。仅存于旧文件的历史用量不会计入预算。启用受预算限制的连接前，请核对历史用量和额度。

## 快速上手

Linux 标准安装使用当前用户的 systemd，详见[安装、升级和回滚](deploy/README.md#systemd)。脚本会构建并安装服务端，注册两个单元，启用套接字并启动服务。

```bash
./scripts/dev/build-install-restart.sh
nuo-server service status
```

已有固定路径下的服务端程序时，首次注册用 `nuo-server service install`，再用 `nuo-server service start`。停止服务和套接字用 `nuo-server service stop`，重启用 `nuo-server service restart`。前台运行可单独使用 `nuo-server run`。

服务启动后会在平台状态目录发布 discovery 记录，并提供本地 IPC 与 WebSocket/HTTP 服务。插件由所属仓库构建并暂存，再通过服务端公开控制面安装与准入：

```bash
(cd ../providers/commandcode-goat && python3 ../../nuo-lib/scripts/plugin.py build)
nuo-server plugin install ../providers/commandcode-goat/dist/commandcode-goat
nuo-server plugin approve provider commandcode-goat
```

离线 authoring 命令由服务端二进制直接提供：

```bash
nuo-server plugin init DIR --kind provider|role|tool-stdio
nuo-server plugin test DIR --hook NAME --input JSON
nuo-server plugin check DIR
nuo-server plugin pack DIR --out DEST
```

## 文档

- [快速上手 (Getting Started)](docs/tutorials/getting-started.md)
- [操作指南 (How-To Guides)](docs/how-to/index.md)
- [架构总览 (Architecture Overview)](docs/explanation/architecture-overview.md)
- [Wire 协议参考 (Wire Protocol Reference)](docs/reference/wire-protocol.md)
- [参考文档 (Reference)](docs/reference/index.md)
- [本地开发 (Local Development)](docs/dev/local-dev.md)
- [测试 (Testing)](docs/dev/testing.md)
- [架构决策记录 (ADR)](docs/adr/README.md)
- [服务端职责划分](docs/dev/subsystems.md)
