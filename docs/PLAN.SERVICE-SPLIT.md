# 实施计划：配置状态与 AppService 拆分

> 状态：全部阶段（0–6）已完成 · 统计数据取自 v0.6.2 · 现有分层见[架构说明](ARCHITECTURE.md)

**`AppModel` 的结构不拆，改变它的持有和发布方式；`AppService` 按状态归属拆成组件。** 目标是让读取配置和生成界面快照不再等待任何写入，让互斥关系由类型和模块私有性保证，并为后续数据面后端留出接口。

## 1. 现状

| 问题 | 数据（生产代码 / 含测试） |
| --- | --- |
| 配置状态分散（阶段 2 已合并） | 原 `model`、`settings`、`revisions`、`active_profile`、`subs`、`profiles` 共 6 把锁，一次保存依次获取其中 3–4 把（现已合并为 `ConfigStore`，读取无锁） |
| 写路径不统一（阶段 1 已收口） | 原有 `commit_model_change*` / `save_model_change*` 44 处（含测试 8 处）；原地修改后调用 `persist_model*` 25 处，原地写 `model` 的生产代码约 30 处（现已统一收口至 `service/config_store.rs`，`persist_model*` 已删除） |
| 读路径整体克隆（阶段 2 已改 `Arc`） | 原 `.model()` 231 处，`.settings()` 130 处（现 `model()`、`settings()`、`subscriptions()`、`profiles()` 均返回 `Arc`，设置写入改为字段级编辑） |
| 互斥依赖字符串（阶段 4 已收口） | 原 `set_busy` 115 处，直接 `busy.write()` 50 处，核心 `is_busy` 109 处（含测试），界面引用约 98 处（现已全部替换为 `OpKind`、`OpSet`、`OpRegistry` 与 RAII `OpGuard` / `SharedOpGuard`，`CoreManager` 生命周期入口以 `&OpGuard` 为准入参数，代码中已无字符串 `busy` 键） |
| 操作锁重复（阶段 4–5 已私有化） | `CoreManager`、`MeshController` 与统计模块各自的 `operation` 异步锁已私有化在所属组件内部，保留排队语义并与 `OpKind` / RAII `OpGuard` 的准入拒绝语义分层共存 |
| 内核差异外泄（阶段 6 已收口） | 原 `service.rs` 与 `service/` 下 `CoreKind::` 分支 53 处（生产代码约 21 处），界面 16 处；现已统一引入 `DataPlane` 接口与版本门控 `capabilities(version)`，适配器、二进制管理、解析入口与设置选择项之外已无生产代码按 `CoreKind` 分支 |
| 单体规模（阶段 5 已拆分） | 原 `service.rs` 11,989 行，`Inner` 有 86 个字段（56 个带独立锁）；现 `Inner` 仅保留门面基础设施字段与 8 个私有字段组件（`ConfigStore`、`Shell`、`Probes`、`Telemetry`、`Diagnostics`、`SystemIntegration`、`MeshService`、`Engine`），子模块无法绕过组件访问锁 |

原地修改的写路径在保存失败时不回退内存，且多处丢弃错误，例如 [`set_dns_enabled`](../crates/xrose-core/src/service.rs)：

```rust
pub fn set_dns_enabled(&self, enabled: bool) {
    {
        let mut model = self.inner.model.write();
        model.dns.enabled = enabled;
    }
    let _ = self.persist_model_domains(&[ConfigSubdomain::Dns]);
    self.mark_dirty();
}
```

除 `commit_model_change*` / `save_model_change*` 与原地修改加 `persist_model*` 外，还存在第三类写入（自定义事务）：

- `commit_mcp_transaction`：同时修改模型与设置
- `restore_pre_commit_state`：整体写回提交前的模型与设置
- `commit_config_import`：同时修改模型与订阅
- `mesh_sync` 合并：同时修改模型、订阅与 `mesh.profiles`
- `update_node`、`select_node` 与路由动作（`service.rs` 约 6960 行）：各自持有写锁完成克隆、校验、保存与发布
- `failed_connections` 添加规则：自行克隆、保存并发布
- `MeshController::commit_exit` / `commit_system_exit`：在同一个 SQLite 事务中提交模型与组网配置
- 切换 / 新建配置档（`switch_profile` / `create_profile`）：绕过统一写入口，`switch_profile` 先发布内存再写入活动配置档

统一写入口先获取目录文件锁 `DirectoryWriteLock`，再获取 `model` 写锁。`save_model_change_domains` 与各自定义事务在持有写锁期间写入 SQLite；`persist_model_domains` 在写入 SQLite 前已释放写锁。主窗口的定时刷新在后台线程读取快照，托盘浮窗的定时刷新和操作后的即时刷新则在界面线程同步调用 `snapshot()`，会等待持有写锁的写入。

此外，`snapshot()` 原先还包含磁盘 I/O（阶段 3 已消除，`UiSnapshot` 已改为发布式 `Arc` 分片，仅加载指针与原子标志）：

- 原每次调用经 `binaries().list()` 读取并解析清单文件（现已在 `BinaryManager` 中内存缓存，安装 / 删除 / 登记时刷新）
- 原跨天后的首次调用经 `current_probe_budget_used` 查询 SQLite（现通过无锁 `ArcSwap<ProbeBudgetCache>` 按日历日判断，跨天直接返回 0）
- `UiSnapshot.logs` 已移出快照，`mcp/resources.rs` 直接读取 `logs()`

## 2. 目标结构

### 2.1 配置状态

六把锁合并为一个整体替换的不可变快照。读取只加载指针，写入串行执行。

```rust
pub struct ConfigState {
    pub profile_id: Option<String>,
    pub model: Arc<AppModel>,
    pub settings: Arc<Settings>,
    pub subscriptions: Arc<Vec<Subscription>>,
    pub profiles: Arc<Vec<ProfileMeta>>,
    pub rev: ProfileRevisions,
}

pub struct ConfigStore {
    current: ArcSwap<ConfigState>,
    writer: Mutex<()>,
    store: Arc<Store>,
}
```

`ConfigStore::edit(domains, base_rev, change)` 是唯一常规写入口，其中 `base_rev` 为 `Option`，`change` 闭包作用于整个 `ConfigState` 草稿（模型、设置、订阅），在 `writer` 内依次执行：

1. 校验调用方给出的基线修订（若提供）。
2. 在草稿上应用修改并执行领域校验；若设置变更影响 `sync_inbounds`，在同一次 `edit` 中同步更新 `model.inbounds`。
3. 写入存储。
4. 推进所涉子域的修订号。
5. 替换 `current`。

任一步失败都不改变 `current`。磁盘 I/O 仍在 `writer` 下完成，读取方不等待它。模型、设置与修订号同时发布，[MCP 服务](MCP.md)的基线检查成为入口内的一次比较。提交后的副作用（重载、统计、看门狗、清理 `updates` 等）由门面层按新旧状态差异分发，不在 `writer` 内执行。

另设 `switch_profile` 与 `create_profile` 入口，负责整体替换模型并重置修订号，先完成存储写入再发布 `current`。

加锁顺序固定为 `DirectoryWriteLock` → `ConfigStore::writer`（`DirectoryWriteLock` 同线程可重入，外层持锁调用 `ConfigStore` 不会反向嵌套；配置读取通过 `ArcSwap::load_full` 无锁完成）。

`MeshController.profiles` 已在阶段 2 改为独立的 `ArcSwap<Vec<MeshProfile>>` 加 `profiles_writer: Mutex<()>`（不并入 `ConfigState` 以避免耦合组网控制器逻辑），`mesh_profiles()` 与 `mesh.snapshot()` 的配置读取同样无锁。

`arc-swap = "1"` 已在 `[workspace.dependencies]` 与 `crates/xrose-core/Cargo.toml` 声明。

`AppModel` 不按子域拆成多个 `Arc` 字段。拆分只能省去写入时的一次深克隆，而写入的主要成本是整份配置的序列化、加密与 SQLite 写入。测量显示克隆成为瓶颈后再评估；工作区的 `serde` 已启用 `rc`，届时持久化格式不变。

### 2.2 组件

`AppService` 保留为门面，界面与 MCP 的调用方式不变。`rt`、`shutdown`、`shutting_down`、`paths` 留在门面，`Store` 由各组件共享 `Arc<Store>` 而非由 `ConfigStore` 独占；其余 `Inner` 字段按归属移入组件，字段私有，组件外无法获取其内部锁。

| 组件 | 接管的 `Inner` 字段 | 对外发布 |
| --- | --- | --- |
| `ConfigStore` | `model`、`settings`、`revisions`、`active_profile`、`subs`、`profiles`、`route_import`、`config_import` | `Arc<ConfigState>` |
| `Engine`（扩充现有 `CoreManager`） | `core`、`local_binaries`、`reload`、`reload_wake`、`reload_done_tx`、`compiled`、`compiled_json`、`validation`、`core_generation`、`apply_seq`、`core_recovery`、`network_recovering`、`startup_started`、`last_start_failed`、`failed_proxy_probe` | 进程状态、编译结果、应用回执 |
| `SystemIntegration` | `proxy`、`proxy_backend`、`proxy_observation`、`proxy_requests`、`pac`、`helper`、`helper_lock`、`helper_update_attempted`、`install_lock` | 系统代理与提权助手状态 |
| `Telemetry` | `traffic`、`statistics`、`connections`、`rate_tracker`、`proxies`、`vpn_endpoints`、`vpn_monitor`、`failed_connections`、`failed_connections_view`、`recording`、`trace`、`trace_generation` | `Arc<RuntimeView>` |
| `Probes` | `latency`、`health`、`health_views`、`probe_budget_*`、`downloads`、`node_locations` | HTTP 测速与健康视图 |
| `MeshService` | `mesh` 与全部 `mesh_*` 字段、`exit_policy_revision`、`tailremote`、`tailremote_bridges`、`taildrop_tracker` | `Arc<MeshView>` |
| `Diagnostics` | `doctor`、`doctor_generation`、`network_report`、`dns_comparison`、`nat_probe`、`recovery_note` | 诊断结果 |
| `Shell` | `toasts`、`toast_seq`、`busy`、`tasks`、`updates`、`rule_set_updates`、`rule_set_lock`、`notification_sender`、`mcp` | 提示、后台任务、操作状态 |

组件只依赖 `ConfigStore`（只读）、共享的 `Arc<Store>` 与 `Shell`，彼此不直接访问。需要修改配置的流程——包括 `MeshService`（出口提交、`sync_outbounds`）、自动切换节点、失败连接加规则以及跨组件流程（例如进入组网模式）——统一留在门面层作为显式用例函数调用 `ConfigStore::edit`，组件只提供作用于配置草稿的纯函数。

### 2.3 加锁规则

| 层级 | 内容 | 约束 |
| --- | --- | --- |
| 操作守卫 | 枚举 `OpKind` 与 RAII 守卫，取代字符串 `busy` 键 | 支持 `try_acquire(&[OpKind]) -> Option<Guard>` 非阻塞多键原子占用、互斥组（`latency` / `download` / `reachability` / `auto-probe`）、占用时同步执行回调（供 `claim_config_apply` 更新 `reload`）；守卫为 `'static + Send` 可移入异步任务；释放时清除状态并唤醒重载；阻塞式获取时先组网后内核 |
| 异步操作锁 | `CoreManager`、`MeshController`、`StatisticsState` 各自的 `operation` 锁 | 保留排队语义，与 `OpKind`（拒绝语义）并存，在所属组件内部私有化 |
| 配置写锁 | `ConfigStore::writer` 与 `DirectoryWriteLock` | 顺序为 `writer` → `DirectoryWriteLock`（或外层已持有文件锁）；可跨磁盘 I/O，不跨 `await` |
| 组件内叶子锁 | 仅保护本组件的内存状态 | 不跨 `await`，不跨 I/O，不同时持有两把 |

`Engine` 的启动、停止与应用方法以操作守卫的引用为参数，未取得准入的调用无法通过编译。带作用域的键（如按节点区分的测速）使用 `OpKind` 加可选标识表示。

### 2.4 界面快照

`UiSnapshot` 改为若干 `Arc` 分片的组合，`snapshot()` 只加载指针。

- 配置分片直接引用 `ConfigState`。
- `RuntimeView` 与 `MeshView` 由所属组件在状态变化时发布。隐私遮罩在发布时执行一次，隐私模式切换时重新发布。
- 二进制清单在 `CoreManager` 中缓存，安装 / 删除时刷新，`snapshot()` 不再读取磁盘清单文件。
- 日志移出快照：`UiSnapshot.logs` 目前仅 `mcp/resources.rs` 使用，日志页已按 `log_revision` 直接读取 `logs()`。
- 组网出口节点的显示名称由 `MeshView` 提供，不再改写模型副本。
- 界面中存在直接改写快照字段的代码（`ui/mod.rs` 中的 `self.snapshot.trace = ...` 以及 `mesh_popover.rs` 测试十余处），改用 `Arc` 后需通过 `Arc::make_mut` 或调整写法处理。
- 现有 40 处 `let mut settings = x.settings()` 先读取修改再写回，阶段 2 改为字段级编辑。

### 2.5 数据面接口

组件拆分完成后，将 `Engine` 对内核的依赖收敛为一个接口。接口只包含 Xray 与 sing-box 均能实现的方法。由于原生 trait `async fn` 不支持 `dyn` 且不保证 `Send`，实际实现使用工作区已声明的 `async-trait`，或对两个后端采用枚举分发。

```rust
#[async_trait::async_trait]
pub trait DataPlane: Send + Sync {
    fn capabilities(&self, version: Option<&Version>) -> Capabilities;
    fn compile(&self, cfg: &ConfigState, ctx: &CompileContext) -> Result<CompiledConfig>;
    async fn validate(&self, compiled: &CompiledConfig) -> Result<ValidationReport>;
    async fn start(&self, compiled: &CompiledConfig) -> Result<Box<dyn Running>>;
    /// Live when the backend can swap in place; Restart otherwise.
    async fn apply(&self, running: &mut dyn Running, next: &CompiledConfig) -> Result<ApplyMode>;
    async fn select(&self, running: &dyn Running, group: &str, node: &str) -> Result<ApplyMode>;
    async fn poll(&self, running: &dyn Running) -> Result<RuntimeSample>;
}
```

- 「校验、替换、失败恢复」的流程位于接口之上，各后端共用。
- `apply` 与 `select` 返回 `Live` 或 `Restart`。现有内核按原方式重启；支持原地更新的后端返回 `Live`。
- [`core/mod.rs`](../crates/xrose-core/src/core/mod.rs) 与 [`system/tun_process.rs`](../crates/xrose-core/src/system/tun_process.rs) 中直接读写编译结果 JSON 的代码，改为适配器上的类型化方法。
- `CoreKind::capabilities()` 与适配器内的版本门控合并为 `capabilities(version)`。
- 进程内运行、事件流等 [Project Xristina](MILESTONE.M1.PROJECT-XRISTINA.md) 专有能力在 M1 启动时再加入接口。

## 3. 实施阶段

每个阶段独立合并。合并条件为 `cargo build --workspace` 无警告且 `cargo test -p xrose-core` 通过。阶段 1–3 不移动组件代码，完成后读取路径不再等待写入。

| 阶段 | 内容 | 完成标准 |
| --- | --- | --- |
| 0 护栏 | 建立 Linux 与 Windows 的合并前检查（构建、测试、格式、非阻断 clippy）；先格式化 `crates/xrose-app/src/window_effects.rs`；新增标有 `#[ignore]` 的「写入停在存储层时 `snapshot()` 仍立即返回」测试；记录现有锁顺序 | 检查运行；`--ignored` 运行新增测试按预期失败且不挂起 |
| 1 写路径收口 | 消除原地修改与自定义锁内事务，所有模型写入经 `service/config_write.rs` 入口；保存错误向上返回或提示；测试改用专用辅助函数设置模型 | `inner.model.write()` 仅出现在 `service/config_write.rs`；`persist_model*` 删除；新增「保存失败时内存与修订号不变」的测试 |
| 2 `ConfigState` | 合并六把锁；`model()` 与 `settings()` 返回 `Arc`；设置改为字段级编辑；去掉阶段 0 测试的 `#[ignore]` | 阶段 0 的测试通过；读取配置不加锁 |
| 3 快照分片 | 按 2.4 节拆分并改为发布式；缓存二进制清单与跨天预算 | `snapshot()` 只加载指针，不做磁盘 I/O；主窗口与托盘浮窗行为不变 |
| 4 操作守卫 | 引入 `OpKind` 与 RAII 守卫；`UiSnapshot.busy` 改为枚举集合 | 代码中无字符串 `busy` 键 |
| 5 组件拆分 | 按耦合由低到高抽出：`Shell`、`Probes`、`Telemetry`、`Diagnostics`、`SystemIntegration`、`MeshService`、`Engine`；测试随组件迁出 | `service.rs` 仅保留门面与跨组件用例；子模块不经 `use super::*` 访问其他组件的字段 |
| 6 数据面接口 | 引入 `DataPlane`；合并能力查询 | 适配器与二进制管理以外（含 `service.rs`）不按 `CoreKind` 分支；界面按能力判断 |

阶段 0 的 Linux 检查是前提：热重载的主要回归测试 `running_core_reloads_saved_edits_and_keeps_working_config_on_failure` 标有 `#[cfg(unix)]`，在 Windows 上不运行。当前 `cargo clippy --workspace --all-targets` 基线存在 1 个 Windows 下的 deny 级错误（`core/job.rs`）及约 210 个警告，在阶段 0 中先设为非阻断检查。

## 4. 风险

- **设置整体写回。** `update_settings` 接收完整的 `Settings` 并整体替换。界面、MCP 与后台任务各自读取、修改再写回时，后写入者覆盖先写入者的字段。阶段 2 改为在写入口内按字段修改。
- **MCP 回滚整体写回。** `restore_pre_commit_state` 会将提交前的整份模型与设置写回，覆盖期间界面上产生的修改。阶段 2 改为带基线的 `edit`。
- **保存失败的行为变化。** 阶段 1 之后，保存失败不再改变内存状态，原先「界面已变化但未落盘」的情形变为明确报错。涉及的调用处需逐一核对提示文案。
- **测试直接写锁。** `service.rs` 及子模块测试中有 19 处直接写入 `inner.model`，阶段 1 需先提供等价的测试辅助函数。
- **阶段 5 的顺序。** `MeshService` 与 `Engine` 相互调用最多，放在最后抽出，每个组件单独合并。

## 5. 不在范围内

- `settings.json` 与 SQLite 之间的跨存储事务。
- 编译警告与错误的类型化及双语支持。
- `AppModel.inbounds` 与 `Settings` 的重复：合并进 `ConfigState` 后二者不再有加锁耦合，模型层面的去重另行处理。
- 持久化格式与 `SCHEMA_VERSION` 变更。

## 附录：现有锁顺序（阶段 0 记录）

### 同步锁与文件锁

> 阶段 2 更新：原 6 把配置读写锁已合并为 `ConfigStore`（`ArcSwap<ConfigState>` + `writer: Mutex<()>`），配置写路径统一为 `DirectoryWriteLock` → `ConfigStore::writer`；`MeshController.profiles` 已改为 `ArcSwap<Vec<MeshProfile>>` + `profiles_writer: Mutex<()>`；所有配置与组网配置读取均无锁，设置副作用（含 `updates` 清理）在释放 `writer` 后执行。

阶段 0 原始记录：

- `DirectoryWriteLock` → `model.write` → `settings.write` → `revisions` → `active_profile`（`commit_mcp_transaction`、`restore_pre_commit_state`）
- `DirectoryWriteLock` → `model.write` → `subs.write` → `mesh.profiles.write`（`config_import`、`mesh_sync`）
- `model.write` → `mesh.profiles.write`（`MeshController::commit_exit` / `commit_system_exit`）
- `DirectoryWriteLock` → `settings.write` → `updates`（`save_settings`）
- `settings.read` → `busy.write` → `reload`（`claim_config_apply`）
- `busy.write` → `core_recovery`（`start_core` 启动路径）
- `model.read` → `settings.read` → `revisions.read`（`read_model_with_revisions`）

### 异步 `operation` 锁

- `MeshController.operation` → `CoreManager.operation`：`switch_system_exit`、`mesh_exit` 等路径持有 `mesh.operation` 期间经 `reconcile_mesh`（调用 `core.apply_mesh_coexistence`）和 `activate_mesh_runtime`（调用 `core.start` / `core.reload`）获取 `core.operation`。不存在反向嵌套；`prepare_helper_disruption` 在释放 `core.operation` 后再获取 `mesh.operation`。
- `CoreManager.operation`：仅保护 `CoreManager` 内部准备、启停、重载、共存应用与 live 切换，不反向获取 `mesh.operation` 或 `statistics.operation`。
- `StatisticsState.operation`：仅串行化流量统计轮询、落盘、清理与开关修改，不与 `core.operation` 或 `mesh.operation` 嵌套；修改统计开关时在持有该锁期间通过 `spawn_blocking` 调用 `save_settings`（即 `statistics.operation` → `DirectoryWriteLock` → `settings.write` → `updates`）。
- `MeshController.operation` 与 `busy "mesh"` 的关系：前台组网操作（连接、断开、转发编辑、出口切换、断线重连）先检查并写入 `busy "mesh"` 以拒绝并发请求，再在异步任务中等待 `mesh.operation`；后台任务、测速、退出策略同步、配置同步及 `busy "core"` 下的模式切换直接等待 `mesh.operation`，按队列顺序执行而不拒绝。
