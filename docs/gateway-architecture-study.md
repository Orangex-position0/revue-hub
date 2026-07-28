# AI 网关常用架构学习文档

调研日期：2026-07-28

## 结论

对 Revue Hub 这类 AI 网关，建议采用“网关分层 + Clean 的依赖方向 + DDD 的领域语言”，不要完整套 DDD 战术模式，也不要为了 Clean Architecture 建四层目录模板。

更具体一点：

- 热路径按网关请求生命周期组织：接入、鉴权、限流、路由、上游调用、响应流、日志和指标。
- 核心规则用领域语言命名：Virtual Key、Team、Model、Model Deployment、Provider、Fallback、Budget、Request Log。
- 对外部依赖用端口隔离：Provider Client、Repository、Clock、Hasher、Metrics、Rate Limiter。
- 不急着做 Aggregate、Factory、Repository interface 泛滥、Domain Event 总线。MVP 里这些大概率是多余的。

一句话：不是“DDD 项目”，而是“网关项目里借 DDD 的边界和语言，借 Clean 的依赖倒置”。

## 为什么网关和普通业务系统不一样

普通业务系统的复杂度通常来自业务规则：订单、合同、审批、履约、财务状态机。DDD 很适合这种场景，因为同一个名词在不同上下文含义不同，实体生命周期长，规则会在对象之间协作。

网关的复杂度主要来自流量路径和横切策略：

- 对调用方隐藏后端服务和协议差异。
- 集中处理认证、鉴权、限流、TLS、日志、监控、缓存、转发、重试、回退。
- 在低延迟路径里避免数据库和外部系统抖动。
- 在控制面管理模型、密钥、路由规则、预算和审计数据。

Microsoft 的 API Gateway 文档把网关定义为客户端和服务之间的集中入口，常见职责是反向代理、路由、认证、SSL/TLS、限流、日志和监控。Kong 也是用 Service、Route、Consumer、Plugin 这类网关对象表达系统，而不是用订单式的领域对象模型。Envoy 更极端，它的核心语言是 Listener、Filter Chain、Route、Cluster、Endpoint，这些都是流量处理概念。

所以，网关的第一架构语言应该来自请求生命周期，而不是来自企业业务建模。

## Clean Architecture 能借什么

Clean Architecture 的核心价值不是四个圈的目录，而是依赖规则：越核心的策略越不应该依赖外部框架、数据库、HTTP、UI。它还强调业务规则可测试，数据库和 Web 框架是外层细节。

这对网关很有用，但要轻用：

- 路由决策不要直接绑死 `reqwest`、`sqlx`、`axum`。
- 鉴权和模型访问检查可以接收普通结构体，返回普通结果。
- Provider 调用、数据库、Redis、指标系统放在边界外。
- HTTP handler 只做协议解析、调用核心逻辑、映射响应。

适合 Revue Hub 的最小 Clean 形态：

```text
src/
  http/          # axum routes, extractors, response mapping
  gateway/       # request pipeline orchestration
  routing/       # model deployment selection, fallback
  auth/          # virtual key auth, model access, rate limit decision
  providers/     # OpenAI-compatible upstream adapter
  storage/       # postgres repositories
  telemetry/     # tracing, metrics, request log write path
```

这不是教条分层。判断标准只有一个：某段逻辑如果不启动 HTTP server、不连数据库也应该能测，就不要把它写进 handler。

## DDD 能借什么

DDD 最值得借的是战略设计，不是战术对象模板。

应该借：

- Ubiquitous Language：让代码、文档和 UI 都使用同一套词。Revue Hub 已经在 `CONTEXT.md` 里定义了 Virtual Key、Team、Model Deployment、Provider、Fallback 等词，这是正确方向。
- Bounded Context：不同上下文允许同一个词有不同模型。例如控制面的 Model 配置，和数据面的路由候选部署，不一定要是同一个结构体。
- Context Map：把 Gateway、Provider、Admin Console、Storage、Telemetry 的关系说清楚。
- Anti-Corruption Layer：Provider adapter 不要让 OpenAI、Azure、Anthropic 的字段形状污染内部路由模型。

暂时不该借：

- 为每个名词建 Entity 和 Value Object。
- 为每个表建 Repository trait。
- 聚合根、领域事件、规格模式、领域服务大礼包。
- 为“以后支持复杂组织层级”预埋一整套租户模型。

DDD 的战术模式在“规则丰富、状态长生命周期、领域对象承担行为”时才划算。AI 网关 MVP 的核心对象更像配置和策略输入，很多逻辑是请求路径上的函数式决策，强行做富领域模型容易变成贫血对象加一堆服务类。

## LiteLLM 采用了什么架构

LiteLLM 没有表现为传统 DDD 或完整 Clean Architecture。它更像按产品能力和运行路径分模块：

- Proxy Server：OpenAI 兼容 HTTP 入口。
- Virtual Key、Team、Budget、Rate Limit：网关治理。
- Router：负载均衡、重试、fallback、模型组。
- LiteLLM SDK：统一调用入口和 provider translation。
- Provider adapters：100+ 模型提供商适配。
- DB、Redis、Callbacks、Guardrails：持久化、缓存、观测和策略扩展。

官方请求生命周期很清楚：客户端请求进入 LiteLLM Gateway，先做虚拟密钥和预算检查，cache miss 时读 DB；然后做 key/user/team/server 级限流；之后进入 Router 做 load balancing、fallback 和 retry；再通过 LiteLLM SDK 做 provider translation；响应返回后，spend logging、限流计数更新和 logging callbacks 走异步后台任务。

这说明 LiteLLM 的架构重心是“网关能力内聚”，不是“领域模型纯粹”。它有清晰的产品语言，也有运行路径分层，但代码组织更直接，很多模块按功能命名。

对 Revue Hub 的启发：

- 可以学 LiteLLM 的请求生命周期，不必学它的大型 Python 代码形态。
- Router 是核心，不要把 fallback、retry、provider 选择散落在 handler 里。
- DB 写入尽量不要卡在主请求路径，尤其是请求日志和 spend 统计。
- Virtual Key 不只是认证字符串，它应该绑定模型访问、限流、预算和审计归因。

## 架构选择对比

| 选项 | 好处 | 问题 | 适合度 |
| --- | --- | --- | --- |
| 直接按功能分模块 | 快，贴近网关运行路径 | 模块边界容易随功能膨胀变乱 | 适合 MVP，但要守住核心边界 |
| 完整 Clean Architecture | 可测试，外部依赖隔离清楚 | 容易制造过多 DTO、port、adapter | 借依赖方向，不套模板 |
| 完整 DDD | 适合复杂业务规则和组织建模 | 对网关 MVP 偏重，容易空转 | 不建议完整采用 |
| Clean + 领域语言 | 轻，能保留清晰边界 | 需要团队自律，不靠模板兜底 | 最适合 Revue Hub |

## Revue Hub 建议架构

### 数据面

数据面是热路径，目标是短、稳、可测：

```text
HTTP request
  -> parse OpenAI-compatible chat completion
  -> authenticate virtual key
  -> check model access
  -> check rate limit
  -> resolve model deployments
  -> call provider with fallback
  -> stream or return response
  -> emit metrics and async request log
```

数据面的核心模块：

- `auth`：Virtual Key 校验、Model Access、Rate Limit decision。
- `routing`：Model 到 Model Deployment 的解析、排序、fallback 边界。
- `providers`：OpenAI-compatible adapter，后续再加其他 Provider Kind。
- `gateway`：把 auth、routing、providers 串成一次请求生命周期。
- `telemetry`：metrics、tracing、Request Log。

### 控制面

控制面可以更接近 CRUD：

- Model 管理。
- Model Deployment 管理。
- Provider 管理。
- Virtual Key 管理。
- Request Log 查询。

这里不需要假装每个管理动作都是复杂用例。MVP 里薄 service + repository 足够。等出现复杂规则，比如 team budget enforcement、key rotation policy、routing rule rollout，再把对应逻辑提到更核心的位置。

### 依赖方向

建议守住这条简单规则：

```text
http -> gateway -> auth/routing/domain
storage -> auth/routing/domain
providers -> auth/routing/domain
telemetry -> gateway/domain events or plain records
```

核心层可以定义普通数据结构和少量 trait，但不要为“可能换数据库”“可能换 Web 框架”提前建一堆接口。只有两个实现、测试确实需要 fake、或外部系统确实不稳定时，再抽 trait。

## 判断一个设计是否过度

出现这些信号，说明 Clean/DDD 用重了：

- handler 只是转一层 service，service 又只是转一层 use case，use case 又只是转 repository。
- 每个表都有同名 entity、DTO、command、repository trait、repository impl。
- `VirtualKeyService` 里全是过程代码，`VirtualKey` 自己没有任何不变量。
- 为 MVP 不会实现的 Organization、复杂 RBAC、Policy Engine 建好了目录。
- 为 OpenAI-compatible 这一个 provider kind 建 provider factory 和 plugin registry。

出现这些信号，说明架构太散：

- fallback 逻辑在多个 handler 里复制。
- provider 错误到处被字符串匹配。
- 请求日志写入阻塞流式响应。
- Model、Provider、Deployment、Alias 在不同文件里含义不一致。
- HTTP request body 结构直接流进数据库和路由策略。

## 推荐落地原则

1. 先按请求生命周期分模块。
2. 用 `CONTEXT.md` 的领域词汇命名代码，不要引入同义词。
3. 路由、fallback、模型访问、限流决策写成可单测的纯逻辑或近纯逻辑。
4. Provider adapter 是反腐层，只在边界处理上游字段差异。
5. 控制面先 CRUD，数据面认真分层。
6. trait 只给外部依赖和真实多实现点，不给每个结构体自动配接口。
7. 请求返回后的统计、日志、计数更新优先异步化，但鉴权和访问控制必须同步完成。

## 最小目录建议

```text
src/
  main.rs
  app.rs
  http/
    mod.rs
    chat.rs
    admin.rs
  gateway/
    mod.rs
    chat_pipeline.rs
  auth/
    mod.rs
    virtual_key.rs
    model_access.rs
    rate_limit.rs
  routing/
    mod.rs
    model_registry.rs
    fallback.rs
  providers/
    mod.rs
    openai_compatible.rs
  storage/
    mod.rs
    postgres.rs
  telemetry/
    mod.rs
    metrics.rs
    request_log.rs
```

等模块长大再拆，不提前建 `domain/application/infrastructure/interfaces` 四层。Rust 项目里目录名应该帮人找到代码，不应该先证明架构忠诚。

## 一句话决策

Revue Hub 应采用“请求生命周期分层的 AI 网关架构”，核心规则遵循 Clean 的依赖方向，命名和边界借鉴 DDD 的领域语言。完整 DDD 和完整 Clean 模板对 MVP 都偏重，等出现复杂团队层级、预算执法、策略引擎、多 provider kind 后，再把对应局部升级。

## 资料来源

- [LiteLLM 官方文档：Life of a Request](https://docs.litellm.ai/docs/proxy/architecture)
- [LiteLLM 官方文档：Multi-Tenant Architecture](https://docs.litellm.ai/docs/proxy/multi_tenant_architecture)
- [LiteLLM 官方文档：Routing & Load Balancing](https://docs.litellm.ai/docs/routing-load-balancing)
- [LiteLLM GitHub 仓库](https://github.com/BerriAI/litellm)
- [Microsoft Azure Architecture Center：Use API gateways in microservices](https://learn.microsoft.com/en-us/azure/architecture/microservices/design/gateway)
- [Microsoft Azure Architecture Center：Use domain analysis to model microservices](https://learn.microsoft.com/en-us/azure/architecture/microservices/model/domain-analysis)
- [Robert C. Martin：The Clean Architecture](https://blog.cleancoder.com/uncle-bob/2012/08/13/the-clean-architecture.html)
- [Martin Fowler：Bounded Context](https://martinfowler.com/bliki/BoundedContext.html)
- [Martin Fowler：Anemic Domain Model](https://martinfowler.com/bliki/AnemicDomainModel.html)
- [Kong Gateway：Services and Routes](https://docs.konghq.com/gateway/latest/get-started/services-and-routes/)
- [Kong Gateway：Rate Limiting](https://developer.konghq.com/plugins/rate-limiting/)
- [Envoy：Life of a Request](https://www.envoyproxy.io/docs/envoy/latest/intro/life_of_a_request)
