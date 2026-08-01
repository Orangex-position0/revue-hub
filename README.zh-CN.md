# Revue Hub

[English](README.md)

Revue Hub 是一个基于 Rust 的内部团队 AI Gateway。它为 LLM 调用提供统一入口，支持 OpenAI-compatible chat completions、Virtual Key、模型路由、使用记录、指标和轻量 Admin Console。

## 项目目标

团队里的 LLM 调用经常散落在不同服务、脚本和个人 API key 中。Revue Hub 把这些调用收敛到一个网关后面，让团队可以集中管理访问控制、路由、fallback、使用记录和可观测性。

这个项目也用于展示 Rust 后端工程能力：

- 使用 `tokio` 和 `axum` 构建异步 HTTP 服务
- 代理 OpenAI-compatible chat completions
- 支持 streaming 和 non-streaming 响应
- 支持 Virtual Key 认证和模型访问控制
- 支持 Provider 路由、fallback 和 retry 边界
- 使用 PostgreSQL 保存网关状态和请求审计数据
- 支持可选的 Redis cache 和 rate limit 路径
- 提供 Prometheus 风格指标和结构化 tracing 日志
- 提供轻量 Admin Console，用于日常网关运维

## v0.1.0 范围

v0.1.0 聚焦最小可用的内部团队 AI Gateway：

- `POST /v1/chat/completions`
- streaming 和 non-streaming 响应代理
- Virtual Key 认证
- 基于 PostgreSQL 状态的模型到 Provider 路由
- 当主 Provider 失败时 fallback 到其他 deployment
- 基于 Virtual Key 的 requests-per-minute rate limit
- 请求日志记录 model、provider、status、latency、fallback 标记和 token usage
- Admin API 和 Admin Console，用于管理 providers、models、deployments、virtual keys、requests 和 metrics
- 本地 mock OpenAI 流程，可以在没有真实 OpenAI API key 的情况下做端到端测试

## v0.1.0 暂不包含

- 完整多租户组织层级
- semantic cache
- prompt policy engine
- MCP gateway
- plugin marketplace
- 所有 LLM Provider adapter
- 复杂 RBAC

这些能力会在核心网关路径稳定后再扩展。

## 架构

Revue Hub 使用简单的 control plane 和 data plane 分层。

Data plane 处理热请求路径：Virtual Key 认证、模型访问检查、rate limit、路由、Provider 转发、streaming、fallback、metrics 和 request logs。

Control plane 处理管理员操作：providers、models、model deployments、virtual keys、model access、usage review 和 metrics。

## 本地开发

启动 PostgreSQL 和 Redis：

```powershell
docker compose up -d
```

启动网关：

```powershell
$env:REVUE_HUB_ADMIN_TOKEN="change-me-local-admin-token"
cargo run
```

打开 Admin Console：

```text
http://127.0.0.1:3000/admin
```

默认配置位于 [config/default.toml](config/default.toml)。环境变量可以覆盖 TOML 默认值，示例见 [.env.example](.env.example)。

## Mock OpenAI E2E

如果你想在没有真实 OpenAI API key 的情况下测试完整网关链路，可以使用本地 mock provider。

启动 PostgreSQL 和 Redis：

```powershell
docker compose up -d
```

启动 OpenAI-compatible mock provider：

```powershell
.\scripts\mock-openai.ps1
```

在另一个 PowerShell 中启动 Revue Hub：

```powershell
$env:REVUE_HUB_CONFIG="config/mock.toml"
$env:REVUE_HUB_ADMIN_TOKEN="change-me-local-admin-token"
$env:MOCK_OPENAI_API_KEY="mock-key"
$env:NO_PROXY="127.0.0.1,localhost"
cargo run
```

打开 `http://127.0.0.1:3000/admin`，输入 Admin Token，为 `gpt-4o-mini` 创建 Virtual Key，然后用返回的 plaintext key 调用网关：

```powershell
curl.exe http://127.0.0.1:3000/v1/chat/completions `
  -H "Authorization: Bearer rh_test_xxxxx" `
  -H "Content-Type: application/json" `
  -d '{\"model\":\"gpt-4o-mini\",\"messages\":[{\"role\":\"user\",\"content\":\"Say hello in one short sentence.\"}]}'
```

预期响应：

```json
{
    "id": "chatcmpl-mock",
    "object": "chat.completion",
    "model": "gpt-4o-mini"
}
```

## 测试

运行默认检查：

```powershell
cargo test --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo fmt --all -- --check
```

运行带 PostgreSQL 和 Redis 的测试：

```powershell
docker compose up -d

$env:REVUE_HUB_TEST_DATABASE_URL="postgres://revue_hub:revue_hub@localhost:5432/revue_hub"
$env:REVUE_HUB_TEST_REDIS_URL="redis://localhost:6379/0"

cargo test --locked -- --test-threads=1
```

为了让集成测试可重复，建议使用干净的临时数据库，而不是本地开发数据库。
