# LiteLLM 架构设计与关键设计

调研日期：2026-07-25

LiteLLM 的核心定位不是“又一个模型 SDK”，而是一个统一 LLM 访问层：对调用方暴露 OpenAI 兼容接口，对下游适配 100+ 模型提供商，并在中间层集中处理鉴权、租户隔离、路由、重试、回退、成本统计、缓存、日志和护栏。

它有两种主要使用形态：

- Python SDK：应用代码直接调用 `litellm.completion()`、`litellm.embedding()` 等统一函数。
- Proxy Server / AI Gateway：把 LiteLLM 部署成中心化网关，调用方继续使用 OpenAI SDK，只需要把 `base_url` 指到 LiteLLM。

## 一句话模型

LiteLLM = OpenAI 兼容入口 + 多提供商适配层 + Router 可靠性层 + 租户/预算/观测治理层。

```mermaid
flowchart LR
    Client["OpenAI SDK / LangChain / curl"]
    Gateway["LiteLLM Gateway"]
    Auth["Virtual key auth\nbudget and model access"]
    Limit["Rate limit\nRPM / TPM / concurrency"]
    Router["Router\nload balance / retry / fallback"]
    SDK["LiteLLM SDK\nprovider translation"]
    Provider["LLM providers\nOpenAI / Anthropic / Bedrock / Vertex / more"]
    Redis["Redis\nkey cache / counters / cooldown"]
    DB["PostgreSQL\nkeys / teams / budgets / spend"]
    Logs["Async logs and callbacks"]

    Client --> Gateway --> Auth --> Limit --> Router --> SDK --> Provider
    Auth <--> Redis
    Auth <--> DB
    Limit <--> Redis
    Gateway -. after response .-> Logs
    Logs -. batch / async .-> DB
```

## 分层架构

### 1. 接入层：OpenAI 兼容网关

Proxy Server 提供 `/chat/completions`、`/responses`、`/embeddings`、`/images`、`/audio` 等 OpenAI 风格端点。调用方通常不需要引入 LiteLLM 专用客户端，只要复用 OpenAI SDK：

```python
import openai

client = openai.OpenAI(
    api_key="sk-1234",
    base_url="http://localhost:4000",
)

response = client.chat.completions.create(
    model="gpt-4o",
    messages=[{"role": "user", "content": "hello"}],
)
```

关键收益很直接：应用侧不关心后端是 OpenAI、Azure OpenAI、Anthropic、Bedrock、Vertex AI 还是自托管模型。提供商差异被压到 LiteLLM 内部。

### 2. 治理层：鉴权、租户、预算、限流

每个请求带 `Authorization: Bearer sk-...`。LiteLLM 用虚拟密钥识别调用方，并把请求关联到 key、user、team、organization 等上下文。

请求进入模型调用前会做几类检查：

- Key 是否存在，是否过期，是否在预算内。
- Key、user、team、organization 是否允许访问目标模型。
- Key、user、team、server 是否触发 RPM、TPM 或并发限制。
- 团队和组织预算是否仍允许继续消费。

LiteLLM 的租户模型是层级式的：

```text
Organization
  Team
    User
      Virtual Key
```

开源版里 Team 和 Virtual Key 已能承担主要租户边界；Organization 和 Org Admin 是企业版层级。每个请求的花费可以同时归因到 key、user、team、organization，适合做内部 chargeback 或 showback。

### 3. Router 层：可靠性和成本策略的核心

Router 是 LiteLLM 最关键的设计点。它接收一个面向用户的 `model_name`，把它解析成一个或多个真实部署，并负责：

- 同一模型组内负载均衡。
- 失败后在同组内部重试。
- 同组不可用时跨模型组 fallback。
- 部署冷却、健康检查、超时控制。
- 基于成本、延迟、使用量、标签、预算等策略选路。

一个典型配置会把多个真实部署挂到同一个 `model_name` 下：

```yaml
model_list:
  - model_name: gpt-4o
    litellm_params:
      model: azure/gpt-4o-prod-a
      api_base: os.environ/AZURE_API_BASE_A
      api_key: os.environ/AZURE_API_KEY_A
  - model_name: gpt-4o
    litellm_params:
      model: openai/gpt-4o
      api_key: os.environ/OPENAI_API_KEY

router_settings:
  routing_strategy: simple-shuffle

litellm_settings:
  fallbacks:
    - gpt-4o: gpt-4o-mini
```

Router 的关键边界是：retry 通常发生在同一个 model group 内，fallback 则离开当前 group，进入配置的后备 group。这让“同模型多部署高可用”和“降级到另一个模型”成为两个清晰的动作。

### 4. 适配层：统一输入输出和提供商翻译

最终调用由 LiteLLM SDK 统一函数发出，例如 `litellm.completion()`、`litellm.embedding()`。这一层负责把 OpenAI 风格请求转换成提供商原生请求，再把响应转回统一格式。

这也是 LiteLLM 能支持大量提供商的主要原因：调用方只面对一个接口，提供商差异落在各 provider adapter 和参数映射里。

一个典型例子是多模态图片 URL。部分提供商支持直接传 URL，部分只支持 base64。LiteLLM 会根据目标提供商能力决定原样转发还是下载并转换，避免调用方到处写分支。

### 5. 数据层：PostgreSQL + Redis

LiteLLM 的数据层分工比较清楚：

- PostgreSQL：持久化 Virtual Keys、Organizations、Teams、Users、Budgets、模型配置、SpendLogs、AuditLogs 等。
- Redis：缓存 key 校验结果、限流计数、冷却状态等高频运行态数据。
- In-memory cache：本地缓存和短生命周期状态，通常作为 Redis 的补充或轻量模式。

官方架构文档强调，请求生命周期不绑定数据库事务。除 cache miss 时读取 key 信息外，花费记录、日志回写和限流使用量更新多在响应返回后异步执行。这个设计减少了 DB 写入对主请求延迟的影响。

## 请求生命周期

```mermaid
sequenceDiagram
    participant C as Client
    participant P as LiteLLM Proxy
    participant R as Redis / Memory Cache
    participant D as PostgreSQL
    participant T as Router
    participant S as LiteLLM SDK
    participant L as LLM Provider
    participant B as Background Tasks

    C->>P: OpenAI-format request + Bearer key
    P->>R: read virtual key / counters
    alt cache miss
        P->>D: load key, team, budget, model access
    end
    P->>R: rate-limit check
    P->>T: route request
    T->>S: call unified completion / embedding
    S->>L: provider-native request
    L-->>S: provider response
    S-->>T: normalized response
    T-->>P: response
    P-->>C: OpenAI-format response
    P-)B: async spend, counters, callbacks
    B-)D: batch / async writes
```

这个链路有一个重要取舍：LiteLLM 把“是否允许调用”放在同步路径，把“记录调用结果”尽量放到异步路径。同步路径守住安全和预算，异步路径承接观测与统计。

## 关键设计

### 设计 1：OpenAI 兼容作为稳定边界

LiteLLM 选择 OpenAI API 形状作为上游稳定边界。应用迁移时不用为每个 provider 学一套 SDK，也不用把 provider-specific 参数散落在业务代码里。

这个设计的代价是：所有能力都要被映射到统一抽象中。Provider 独有能力会通过额外参数、metadata、provider 前缀或特定端点暴露，抽象层需要持续追上模型生态变化。

### 设计 2：model group 把“用户模型名”和“真实部署”解耦

`model_name` 是用户看到的模型名，`litellm_params.model` 是真实 provider deployment。多个部署可以共享同一个 `model_name`，Router 就能在它们之间做负载均衡和重试。

这个设计让平台团队可以在不改应用代码的情况下迁移供应商、扩容部署、做灰度、设 fallback，应用只继续调用同一个模型别名。

### 设计 3：Router 内聚可靠性策略

LiteLLM 没有让业务方自己写“失败就换 Azure，再失败换 Anthropic”这种逻辑，而是把 retry、fallback、cooldown、health check、timeout 统一放进 Router。

这有两个好处：

- 可靠性策略可配置、可审计、可集中演进。
- 业务代码不需要知道供应商故障细节。

风险也很明显：Router 配置会成为生产稳定性的核心面。模型组、fallback 顺序、重试次数、超时和成本策略要一起评审，不能只当 YAML 小改动。

### 设计 4：租户上下文贯穿鉴权、模型访问和花费归因

虚拟密钥不只是 token，它承载了调用方身份和访问边界。Team key 适合生产服务账号，User key 适合个人开发，自上而下的预算和模型列表约束共同决定一次请求能不能发出去。

这里最容易踩坑的是“空模型列表”和特殊 sentinel 的语义。官方文档说明，空列表和 `*` 往往表示允许访问所有 proxy 模型；`all-team-models` 表示继承 team 模型列表，但如果 key 没有关联 team，可能退化成不受限。生产上应该避免模糊默认值，倾向显式模型列表或明确 team 绑定。

### 设计 5：同步路径短，统计和日志异步化

LiteLLM 的架构文档明确说，响应返回后才执行 spend logging、rate-limit accounting 和 logging callbacks 等后台任务，DB 写入不在主请求路径上。

这是一种网关产品常见但重要的取舍：

- 好处：降低尾延迟，减少 DB 写入抖动对在线请求的影响。
- 代价：调用成功返回和统计落库之间存在短暂延迟，审计/账单系统要接受最终一致。

### 设计 6：配置文件是控制平面

`config.yaml` 是 LiteLLM Proxy 的主要控制面，核心区块包括：

- `model_list`：声明用户可见模型别名和真实 provider 参数。
- `router_settings`：声明选路策略、重试、超时、健康检查等。
- `litellm_settings`：声明 SDK 层行为、fallback、callbacks、cache 等。
- `general_settings`：声明 proxy server 级别设置，例如 master key。
- `environment_variables`：声明运行所需环境变量。

这个设计足够朴素，运维友好。真正生产化时，配置变更需要进入代码审查、灰度和回滚流程，因为它直接改变模型访问、成本和可靠性行为。

### 设计 7：扩展点面向平台治理

LiteLLM 的扩展点集中在平台治理面：

- Logging callbacks：接 Langfuse、Datadog、Prometheus、MLflow 等观测系统。
- Guardrails：在请求或响应阶段接入安全、合规、内容策略。
- Custom plugins：修改请求、响应或中间行为。
- Per-team/per-key logging control：企业场景下可按请求禁用部分 callback。

这说明 LiteLLM 的架构重心不是“如何写 prompt”，而是“一个组织怎样安全、可控、可计费地共享模型能力”。

## 生产落地建议

### 最小可用形态

```yaml
model_list:
  - model_name: gpt-4o-mini
    litellm_params:
      model: openai/gpt-4o-mini
      api_key: os.environ/OPENAI_API_KEY

general_settings:
  master_key: os.environ/LITELLM_MASTER_KEY
```

这适合本地开发或小团队试用。缺点是没有数据库时，虚拟密钥、预算和完整 spend tracking 能力有限。

### 团队共享形态

```yaml
model_list:
  - model_name: fast-chat
    litellm_params:
      model: openai/gpt-4o-mini
      api_key: os.environ/OPENAI_API_KEY
  - model_name: strong-chat
    litellm_params:
      model: anthropic/claude-sonnet-4-20250514
      api_key: os.environ/ANTHROPIC_API_KEY

router_settings:
  routing_strategy: simple-shuffle
  num_retries: 2

litellm_settings:
  fallbacks:
    - strong-chat: fast-chat

general_settings:
  master_key: os.environ/LITELLM_MASTER_KEY
  database_url: os.environ/DATABASE_URL
```

这适合开始做统一入口、虚拟密钥、预算和成本统计的团队。Redis 和 PostgreSQL 应该一起上，Redis 承担热路径缓存和计数，PostgreSQL 承担持久记录。

### 生产形态检查清单

- 每个业务方使用独立 team 或 key，不共用 master key。
- 生产服务用 team service account key，个人开发用 user key。
- 模型访问列表显式配置，少用 `*` 和空列表。
- 配置 fallback 时同时评审质量、成本、上下文窗口和合规边界。
- 开启 PostgreSQL 做 key、budget、spend 持久化。
- 开启 Redis 做 key cache、rate limit counters 和 cooldown。
- 把 `config.yaml` 纳入版本管理和变更审查。
- 对 spend tracking 接受最终一致，不把异步落库当同步事务。
- 对日志 callback 做数据分类，敏感请求不要默认全量外发到第三方观测系统。

## 常见误区

| 误区 | 更准确的理解 |
| --- | --- |
| LiteLLM 只是一个 Python SDK | SDK 只是形态之一，Proxy / AI Gateway 才是组织级治理能力的主体。 |
| `model_name` 就是真实模型 | `model_name` 是用户侧别名，真实部署在 `litellm_params.model`。 |
| fallback 等于 retry | retry 多在同一 model group 内，fallback 是跨 group 降级或故障转移。 |
| 有数据库就意味着请求被 DB 事务包住 | 官方架构说明 DB 写多数是响应后的异步后台任务。 |
| 虚拟 key 只是认证字符串 | 虚拟 key 同时绑定模型访问、预算、限流和租户归因。 |
| 空模型列表代表没有权限 | 在 key/team 语义中，空列表常表示允许访问所有 proxy 模型，需要谨慎。 |

## 适合学习 LiteLLM 的源码入口

- `litellm/proxy/proxy_server.py`：Proxy Server 入口和 OpenAI 兼容端点。
- `litellm/router.py`：Router 主类，负责模型组、缓存、重试、fallback、冷却和路由策略。
- `litellm/proxy/auth/`：虚拟密钥、模型访问、用户/team/org 检查。
- `schema.prisma`：Proxy 的数据库表结构。
- `litellm/router_strategy/`：不同选路策略，如 least-busy、lowest-cost、latency-based 等。
- `litellm/integrations/`：日志和观测集成。
- `litellm/llms/`：provider adapter 和请求转换。

## 资料来源

- [LiteLLM 官方文档：Getting Started](https://docs.litellm.ai/)
- [LiteLLM 官方文档：Life of a Request](https://docs.litellm.ai/docs/proxy/architecture)
- [LiteLLM 官方文档：Multi-Tenant Architecture](https://docs.litellm.ai/docs/proxy/multi_tenant_architecture)
- [LiteLLM 官方文档：How Key-Based Auth Works](https://docs.litellm.ai/docs/proxy/key_auth_arch)
- [LiteLLM 官方文档：What is stored in the DB](https://docs.litellm.ai/docs/proxy/db_info)
- [LiteLLM 官方文档：Routing & Load Balancing](https://docs.litellm.ai/docs/routing-load-balancing)
- [LiteLLM 官方文档：Spend Tracking](https://docs.litellm.ai/docs/proxy/cost_tracking)
- [LiteLLM GitHub 仓库](https://github.com/BerriAI/litellm)
- [LiteLLM Router 源码](https://github.com/BerriAI/litellm/blob/main/litellm/router.py)
