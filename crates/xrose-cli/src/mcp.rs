use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, GetPromptRequestParams,
    GetPromptResponse, GetPromptResult, Implementation, JsonObject, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    Prompt, PromptArgument, PromptMessage, ProtocolVersion, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ResourceTemplate, Role,
    ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer, ServiceExt};
use serde_json::{Value, json};
use xrose_core::core::redact_mcp_tokens;
use xrose_core::mcp::error::{McpError, McpErrorCode};
use xrose_core::mcp::ipc::McpIpcClient;
use xrose_core::mcp::owner::{OwnerMeta, count_live_instances, endpoint_display};
use xrose_core::mcp::prompts::list_prompt_descriptors;
use xrose_core::paths::AppPaths;
use xrose_core::settings::Settings;

#[derive(Clone)]
pub struct XroseMcpHandler {
    paths: AppPaths,
    token: String,
}

impl XroseMcpHandler {
    pub fn new(paths: AppPaths, token: String) -> Self {
        Self { paths, token }
    }

    async fn ipc(&self, method: &str, params: Value) -> Result<Value, McpError> {
        McpIpcClient::call(
            self.paths.clone(),
            self.token.clone(),
            method.to_string(),
            params,
        )
        .await
    }
}

impl ServerHandler for XroseMcpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
        .with_server_info(
            Implementation::new("xrose", xrose_core::service::APP_VERSION).with_title("Xrose MCP"),
        )
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28, ProtocolVersion::V_2025_11_25])
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, rmcp::ErrorData>> + Send + '_
    {
        std::future::ready(Ok(ListToolsResult::with_all_items(build_tools())))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, rmcp::ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let ipc_method = match request.name.as_ref() {
            "xrose_read" => {
                if !args
                    .get("uri")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                {
                    return Err(rmcp::ErrorData::invalid_params(
                        "xrose_read 缺少必填字符串参数 uri",
                        None,
                    ));
                }
                "tool.read"
            }
            "xrose_review" => "tool.review",
            "xrose_plan" => {
                if !args.get("kind").and_then(Value::as_str).is_some()
                    || !args.get("target").and_then(Value::as_str).is_some()
                {
                    return Err(rmcp::ErrorData::invalid_params(
                        "xrose_plan 缺少必填参数 kind 或 target",
                        None,
                    ));
                }
                "tool.plan"
            }
            "xrose_commit" => {
                if !args
                    .get("plan_id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                {
                    return Err(rmcp::ErrorData::invalid_params(
                        "xrose_commit 缺少必填参数 plan_id",
                        None,
                    ));
                }
                "tool.commit"
            }
            unknown => {
                return Err(rmcp::ErrorData::invalid_params(
                    format!("未知工具：{unknown}"),
                    None,
                ));
            }
        };

        let result = match self.ipc(ipc_method, args).await {
            Ok(val) => CallToolResult::structured(val),
            Err(err) => CallToolResult::structured_error(err.to_structured_error()),
        };
        Ok(result.into())
    }

    fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListResourcesResult, rmcp::ErrorData>> + Send + '_
    {
        std::future::ready(Ok(ListResourcesResult::with_all_items(build_resources())))
    }

    fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListResourceTemplatesResult, rmcp::ErrorData>>
    + Send
    + '_ {
        std::future::ready(Ok(ListResourceTemplatesResult::with_all_items(
            build_resource_templates(),
        )))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, rmcp::ErrorData> {
        let val = self
            .ipc("resource.read", json!({ "uri": request.uri }))
            .await
            .map_err(map_ipc_error_to_rpc)?;
        let text = serde_json::to_string_pretty(&val)
            .map_err(|e| rmcp::ErrorData::internal_error(e.to_string(), None))?;
        let contents = ResourceContents::text(text, request.uri).with_mime_type("application/json");
        let result = ReadResourceResult::new(vec![contents])
            .with_cache_scope(CacheScope::Private)
            .with_ttl_ms(0);
        Ok(result.into())
    }

    fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListPromptsResult, rmcp::ErrorData>> + Send + '_
    {
        let prompts = list_prompt_descriptors()
            .into_iter()
            .map(|p| {
                let args: Vec<PromptArgument> = p
                    .arguments
                    .into_iter()
                    .map(|a| {
                        PromptArgument::new(a.name)
                            .with_description(a.description)
                            .with_required(a.required)
                    })
                    .collect();
                Prompt::new(
                    p.name,
                    Some(p.description),
                    (!args.is_empty()).then_some(args),
                )
                .with_title(p.title)
            })
            .collect();
        std::future::ready(Ok(ListPromptsResult::with_all_items(prompts)))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, rmcp::ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let val = self
            .ipc(
                "prompt.get",
                json!({
                    "name": request.name,
                    "arguments": args,
                }),
            )
            .await
            .map_err(map_ipc_error_to_rpc)?;
        let description = val
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string);
        let messages: Vec<PromptMessage> = val
            .get("messages")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| {
                        let text = m.pointer("/content/text").and_then(Value::as_str)?;
                        Some(PromptMessage::new_text(Role::User, text))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut res = GetPromptResult::new(messages);
        if let Some(desc) = description {
            res = res.with_description(desc);
        }
        Ok(res.into())
    }
}

fn map_ipc_error_to_rpc(err: McpError) -> rmcp::ErrorData {
    let data = Some(err.to_structured_error());
    let msg = redact_mcp_tokens(&err.message);
    match err.code {
        McpErrorCode::NotFound => rmcp::ErrorData::resource_not_found(msg, data),
        McpErrorCode::InvalidRequest | McpErrorCode::StaleCursor => {
            rmcp::ErrorData::invalid_params(msg, data)
        }
        _ => rmcp::ErrorData::internal_error(msg, data),
    }
}

fn json_object(v: Value) -> Arc<JsonObject> {
    match v {
        Value::Object(map) => Arc::new(map),
        _ => Arc::new(JsonObject::new()),
    }
}

fn build_tools() -> Vec<Tool> {
    let mut read = Tool::new(
        "xrose_read",
        "读取任意 Xrose MCP 只读资源（与 resources/read 共用读取、分页、鉴权与脱敏；目录入口为 xrose://local/catalog）。",
        json_object(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["uri"],
            "properties": {
                "uri": {
                    "type": "string",
                    "pattern": "^xrose://local/.+$",
                    "description": "资源 URI，例如 xrose://local/catalog、xrose://local/status、xrose://local/profiles/{id}/routing"
                },
                "cursor": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
            }
        })),
    )
    .with_title("读取 Xrose 只读视图")
    .annotate(
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
    );
    read.output_schema = Some(json_object(json!({
        "type": "object",
        "required": ["uri", "observed_at", "availability", "data"],
        "properties": {
            "uri": { "type": "string" },
            "observed_at": { "type": "string" },
            "availability": { "type": "string" },
            "availability_reason": { "type": "string" },
            "revision": { "type": "string" },
            "state_token": { "type": "string" },
            "privacy_masked": { "type": "boolean" },
            "data": {}
        }
    })));

    let mut review = Tool::new(
        "xrose_review",
        "审查当前或候选配置与路由路径：uri 与 plan_id 二选一，可指定对比内核与本地路由样本。",
        json_object(json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "uri": { "type": "string", "pattern": "^xrose://local/.+$" },
                "plan_id": { "type": "string" },
                "cores": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["sing_box", "xray"] }
                },
                "sample": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "domain": { "type": "string" },
                        "host": { "type": "string" },
                        "ip": { "type": "string" },
                        "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                        "protocol": { "type": "string", "enum": ["tcp", "udp"] },
                        "process": { "type": "string" }
                    }
                },
                "core_check": { "type": "boolean" }
            }
        })),
    )
    .with_title("静态与内核审查")
    .annotate(
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
    );
    review.output_schema = Some(json_object(json!({
        "type": "object",
        "required": ["core", "core_check", "stages", "findings"]
    })));

    let mut plan = Tool::new(
        "xrose_plan",
        "构建并静态审查配置编辑（kind=config）或运行动作（kind=action）计划；各 op 细粒度参数由 xrose://local/catalog 发布。",
        json_object(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["kind", "target"],
            "properties": {
                "kind": { "type": "string", "enum": ["config", "action"] },
                "target": { "type": "string", "pattern": "^xrose://local/.+$" },
                "base_revision": { "type": "string" },
                "expected_state": { "type": "string" },
                "changes": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 32,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["op", "params"],
                        "properties": {
                            "op": { "type": "string" },
                            "params": { "type": "object" }
                        }
                    }
                },
                "action": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["op"],
                    "properties": {
                        "op": { "type": "string" },
                        "params": { "type": "object" }
                    }
                },
                "verify_with_core": { "type": "boolean" },
                "ttl_secs": { "type": "integer", "minimum": 30, "maximum": 900 },
                "summary": { "type": "string" }
            }
        })),
    )
    .with_title("规划配置与运行变更")
    .annotate(
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(false)
            .open_world(false),
    );
    plan.output_schema = Some(json_object(json!({
        "type": "object",
        "required": ["plan_id", "expires_in_seconds", "diff", "effects", "required_scopes", "review"]
    })));

    let mut commit = Tool::new(
        "xrose_commit",
        "提交已规划的 plan_id（可设 wait_ms 与 rollback_timeout_secs），或以 confirm=true 确认回滚租约；同一计划提交具备幂等性。",
        json_object(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["plan_id"],
            "properties": {
                "plan_id": { "type": "string" },
                "wait_ms": { "type": "integer", "minimum": 0, "maximum": 5000 },
                "rollback_timeout_secs": { "type": "integer", "minimum": 10, "maximum": 120 },
                "confirm": { "type": "boolean" }
            }
        })),
    )
    .with_title("提交变更或确认租约")
    .annotate(
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(true)
            .open_world(false),
    );
    commit.output_schema = Some(json_object(json!({
        "type": "object",
        "required": ["operation_uri", "observed_at", "availability", "data"]
    })));

    vec![read, review, plan, commit]
}

fn build_resources() -> Vec<Resource> {
    let entries = [
        (
            "xrose://local/catalog",
            "catalog",
            "当前授权可见的 MCP 组件、URI 与操作约束",
        ),
        (
            "xrose://local/status",
            "status",
            "运行状态、模式、内核与待应用摘要",
        ),
        (
            "xrose://local/profiles",
            "profiles",
            "配置档列表与当前活动配置档",
        ),
        (
            "xrose://local/global/settings",
            "global_settings",
            "脱敏后的全局客户端设置",
        ),
        (
            "xrose://local/global/subscriptions",
            "global_subscriptions",
            "脱敏后的节点订阅清单",
        ),
        (
            "xrose://local/global/mesh",
            "global_mesh",
            "脱敏后的异地组网配置摘要",
        ),
        (
            "xrose://local/runtime/mode",
            "runtime_mode",
            "工作模式与组网出口实况",
        ),
        (
            "xrose://local/runtime/core",
            "runtime_core",
            "内核进程、版本与能力状态",
        ),
        (
            "xrose://local/runtime/helper",
            "runtime_helper",
            "提权助手可用性与协议版本",
        ),
        (
            "xrose://local/runtime/updates",
            "runtime_updates",
            "客户端与内核更新状态",
        ),
        (
            "xrose://local/runtime/system_proxy",
            "runtime_system_proxy",
            "系统代理与 PAC 意图与实况",
        ),
        (
            "xrose://local/runtime/mesh",
            "runtime_mesh",
            "异地组网实时网络状态",
        ),
        (
            "xrose://local/runtime/health",
            "runtime_health",
            "五维节点健康与场景评分",
        ),
        (
            "xrose://local/runtime/failed_connections",
            "runtime_failed_connections",
            "近期失败连接与修复建议",
        ),
        (
            "xrose://local/runtime/connections",
            "runtime_connections",
            "实时连接明细（按内核能力报告）",
        ),
        (
            "xrose://local/runtime/traffic",
            "runtime_traffic",
            "实时流量计数与速率",
        ),
        (
            "xrose://local/runtime/diagnostics",
            "runtime_diagnostics",
            "网络诊断与追踪状态",
        ),
        (
            "xrose://local/runtime/logs",
            "runtime_logs",
            "脱敏日志事件（默认摘要）",
        ),
        (
            "xrose://local/operations",
            "operations",
            "当前授权发起的 MCP 操作记录",
        ),
    ];
    entries
        .into_iter()
        .map(|(uri, name, desc)| {
            Resource::new(uri, name)
                .with_description(desc)
                .with_mime_type("application/json")
        })
        .collect()
}

fn build_resource_templates() -> Vec<ResourceTemplate> {
    [
        (
            "xrose://local/profiles/{profile_id}",
            "profile_summary",
            "读取指定配置档摘要与计数（不切换活动配置档）",
        ),
        (
            "xrose://local/profiles/{profile_id}/{component}",
            "profile_component",
            "读取指定配置档子组件（nodes/chains/groups/routing/rule_sets/dns/inbounds）",
        ),
        (
            "xrose://local/operations/{id}",
            "operation_detail",
            "按操作 ID 查询提交与回滚状态",
        ),
    ]
    .into_iter()
    .map(|(tpl, name, desc)| {
        ResourceTemplate::new(tpl, name)
            .with_description(desc)
            .with_mime_type("application/json")
    })
    .collect()
}

pub fn command(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(String::as_str);
    match sub {
        Some("status") => status(&args[1..]),
        Some("serve") => serve(&args[1..]).map_err(|e| redact_mcp_tokens(&e)),
        _ => Err("用法：xrose-cli mcp status [--home DIR] | xrose-cli mcp serve [--home DIR] [--grant-file FILE]".into()),
    }
}

fn parse_mcp_args(args: &[String]) -> Result<(AppPaths, Option<PathBuf>), String> {
    let mut home = None;
    let mut grant_file = None;
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        match arg {
            "--home" if home.is_none() => {
                let dir = iter.next().ok_or("--home 缺少目录")?;
                home = Some(PathBuf::from(dir));
            }
            "--grant-file" if grant_file.is_none() => {
                let path = iter.next().ok_or("--grant-file 缺少文件路径")?;
                grant_file = Some(PathBuf::from(path));
            }
            other => return Err(format!("未知参数：{other}")),
        }
    }
    let paths = home
        .as_ref()
        .map(|p| AppPaths::from_root(p))
        .unwrap_or_else(AppPaths::discover);
    Ok((paths, grant_file))
}

fn status(args: &[String]) -> Result<(), String> {
    let (paths, _) = parse_mcp_args(args)?;
    let settings = if paths.settings_file().exists() {
        Settings::load(&paths.settings_file()).map_err(|e| e.to_string())?
    } else {
        Settings::default()
    };
    let live_instances = count_live_instances(&paths);
    let owner_meta = OwnerMeta::read(&paths);
    let conflict = live_instances > 1;
    let running = settings.mcp_enabled && owner_meta.is_some() && !conflict;
    let payload = json!({
        "enabled": settings.mcp_enabled,
        "running": running,
        "conflict": conflict,
        "live_instances": live_instances,
        "endpoint": endpoint_display(&paths),
        "instance_id": paths.instance_id(),
        "owner_meta": owner_meta,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
    );
    Ok(())
}

pub fn resolve_grant_token(grant_file: Option<&Path>) -> Result<String, String> {
    let raw = if let Some(path) = grant_file {
        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| format!("无法读取授权文件 {}：{e}", path.display()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("授权文件必须是普通文件，不能是符号链接或目录".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if (meta.permissions().mode() & 0o077) != 0 {
                return Err("授权文件权限过宽，请将其限制为仅当前用户可读（0600）".into());
            }
        }
        std::fs::read_to_string(path)
            .map_err(|e| format!("读取授权文件 {} 失败：{e}", path.display()))?
    } else {
        std::env::var("XROSE_MCP_GRANT").map_err(|_| {
            "未提供 MCP 授权令牌：请通过 --grant-file 或环境变量 XROSE_MCP_GRANT 传入".to_string()
        })?
    };

    let token = raw.trim().to_string();
    if token.is_empty() || !token.starts_with("xrose_mcp_") || token.len() < 18 {
        return Err("MCP 授权令牌格式无效或为空".into());
    }
    Ok(token)
}

fn serve(args: &[String]) -> Result<(), String> {
    let (paths, grant_file) = parse_mcp_args(args)?;
    let token = resolve_grant_token(grant_file.as_deref())?;
    let handler = XroseMcpHandler::new(paths, token);
    let rt = tokio::runtime::Runtime::new().map_err(|e| format!("创建异步运行时失败：{e}"))?;
    rt.block_on(async move {
        let running = handler
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|e| format!("启动 MCP stdio 服务失败：{e}"))?;
        running
            .waiting()
            .await
            .map_err(|e| format!("MCP stdio 服务异常退出：{e}"))?;
        Ok::<(), String>(())
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use xrose_core::AppService;
    use xrose_core::mcp::grants::{McpComponent, McpScope};
    use xrose_core::mcp::owner::InstanceLease;
    use xrose_core::paths::AppPaths;

    use super::{XroseMcpHandler, resolve_grant_token};
    use rmcp::ServiceExt;

    struct TestDir(std::path::PathBuf);
    impl TestDir {
        fn new() -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("xrose-cli-mcp-test-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct DuplexHarness {
        reader: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        _server_task: tokio::task::JoinHandle<()>,
    }

    impl DuplexHarness {
        async fn start(paths: AppPaths, token: String) -> Self {
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            let handler = XroseMcpHandler::new(paths, token);
            let server_task = tokio::spawn(async move {
                if let Ok(running) = handler.serve(server_io).await {
                    let _ = running.waiting().await;
                }
            });
            let (r, w) = tokio::io::split(client_io);
            Self {
                reader: BufReader::new(r),
                writer: w,
                _server_task: server_task,
            }
        }

        async fn send_raw(&mut self, msg: Value) {
            let line = format!("{}\n", serde_json::to_string(&msg).unwrap());
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
        }

        async fn recv_raw(&mut self) -> Value {
            let mut line = String::new();
            let n = self.reader.read_line(&mut line).await.unwrap();
            assert!(n > 0, "unexpected EOF from MCP server");
            serde_json::from_str(&line).unwrap()
        }

        async fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
            self.send_raw(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }))
            .await;
            self.recv_raw().await
        }
    }

    #[test]
    fn rmcp_protocol_2026_and_2025_cache_hints_tools_and_grant_file() {
        let dir = TestDir::new();
        let paths = AppPaths::from_root(dir.path());
        let _lease = InstanceLease::acquire(&paths).unwrap();
        let service = AppService::with_paths(paths.clone()).unwrap();
        service.set_mcp_enabled(true).unwrap();

        let all_scopes: BTreeSet<McpScope> = McpScope::ALL.into_iter().collect();
        let all_components: BTreeSet<McpComponent> = McpComponent::ALL.into_iter().collect();
        let issued = service
            .create_mcp_grant("CliIntegration", all_scopes, all_components)
            .unwrap();

        let grant_path = dir.path().join("token.txt");
        std::fs::write(&grant_path, format!("{}\n", issued.token)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&grant_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let loaded_token = resolve_grant_token(Some(&grant_path)).unwrap();
        assert_eq!(loaded_token, issued.token);

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let meta26 = serde_json::to_value(rmcp::model::RequestMetaObject::with_client_context(
                rmcp::model::ProtocolVersion::V_2026_07_28,
                rmcp::model::Implementation::new("test-client", "1.0"),
                rmcp::model::ClientCapabilities::default(),
            ))
            .unwrap();

            // 1. Test 2026-07-28: stateless server/discover + private cache hints + xrose_read/review/plan/commit.
            let mut client26 = DuplexHarness::start(paths.clone(), loaded_token.clone()).await;
            let disc = client26
                .request(1, "server/discover", json!({ "_meta": meta26 }))
                .await;
            let versions = disc["result"]["supportedVersions"].as_array().unwrap();
            assert!(versions.iter().any(|v| v == "2026-07-28"));
            assert!(versions.iter().any(|v| v == "2025-11-25"));

            let read26 = client26
                .request(
                    2,
                    "resources/read",
                    json!({ "_meta": meta26, "uri": "xrose://local/catalog" }),
                )
                .await;
            assert_eq!(read26["result"]["cacheScope"], "private");
            assert_eq!(read26["result"]["ttlMs"], 0);

            // Tool-only workflow: xrose_read -> xrose_review -> xrose_plan -> xrose_commit (idempotent)
            let status_read = client26
                .request(
                    3,
                    "tools/call",
                    json!({
                        "_meta": meta26,
                        "name": "xrose_read",
                        "arguments": { "uri": "xrose://local/status" }
                    }),
                )
                .await;
            assert_ne!(status_read["result"]["isError"], json!(true));
            assert!(status_read["result"]["content"][0]["text"].is_string());
            let active_id = status_read["result"]["structuredContent"]["data"]["active_profile"]
                .as_str()
                .unwrap()
                .to_string();

            let routing_read = client26
                .request(
                    4,
                    "tools/call",
                    json!({
                        "_meta": meta26,
                        "name": "xrose_read",
                        "arguments": { "uri": format!("xrose://local/profiles/{active_id}/routing") }
                    }),
                )
                .await;
            assert_ne!(routing_read["result"]["isError"], json!(true));
            let base_revision = routing_read["result"]["structuredContent"]["revision"]
                .as_str()
                .unwrap()
                .to_string();
            let rule_id = routing_read["result"]["structuredContent"]["data"]["rules"][0]["id"]
                .as_str()
                .unwrap()
                .to_string();
            let before_enabled = routing_read["result"]["structuredContent"]["data"]["rules"][0]
                ["enabled"]
                .as_bool()
                .unwrap();

            let plan = client26
                .request(
                    5,
                    "tools/call",
                    json!({
                        "_meta": meta26,
                        "name": "xrose_plan",
                        "arguments": {
                            "kind": "config",
                            "target": format!("xrose://local/profiles/{active_id}"),
                            "base_revision": base_revision,
                            "changes": [{
                                "op": "routing.set_rule_enabled",
                                "params": {
                                    "rule_id": rule_id,
                                    "enabled": !before_enabled
                                }
                            }]
                        }
                    }),
                )
                .await;
            assert_ne!(plan["result"]["isError"], json!(true));
            let plan_id = plan["result"]["structuredContent"]["plan_id"]
                .as_str()
                .unwrap()
                .to_string();

            let review = client26
                .request(
                    6,
                    "tools/call",
                    json!({
                        "_meta": meta26,
                        "name": "xrose_review",
                        "arguments": { "plan_id": plan_id }
                    }),
                )
                .await;
            assert_ne!(review["result"]["isError"], json!(true));
            assert_eq!(review["result"]["structuredContent"]["core_check"], "not_run");

            let commit = client26
                .request(
                    7,
                    "tools/call",
                    json!({
                        "_meta": meta26,
                        "name": "xrose_commit",
                        "arguments": { "plan_id": plan_id }
                    }),
                )
                .await;
            assert_ne!(commit["result"]["isError"], json!(true));
            let op_uri = commit["result"]["structuredContent"]["operation_uri"]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(
                commit["result"]["structuredContent"]["data"]["persistence"],
                "saved"
            );

            // Retrying same plan_id returns the exact same operation idempotently.
            let commit_retry = client26
                .request(
                    8,
                    "tools/call",
                    json!({
                        "_meta": meta26,
                        "name": "xrose_commit",
                        "arguments": { "plan_id": plan_id }
                    }),
                )
                .await;
            assert_eq!(
                commit_retry["result"]["structuredContent"]["operation_uri"],
                op_uri
            );

            // Unknown tool -> JSON-RPC error; forbidden setting -> { ok: false, error: { code, message, retryable } }
            let unknown_tool = client26
                .request(
                    9,
                    "tools/call",
                    json!({ "_meta": meta26, "name": "nonexistent_tool", "arguments": {} }),
                )
                .await;
            assert!(unknown_tool["error"].is_object());

            let settings_read = client26
                .request(
                    10,
                    "tools/call",
                    json!({
                        "_meta": meta26,
                        "name": "xrose_read",
                        "arguments": { "uri": "xrose://local/global/settings" }
                    }),
                )
                .await;
            let settings_rev = settings_read["result"]["structuredContent"]["revision"]
                .as_str()
                .unwrap()
                .to_string();
            let forbidden = client26
                .request(
                    11,
                    "tools/call",
                    json!({
                        "_meta": meta26,
                        "name": "xrose_plan",
                        "arguments": {
                            "kind": "config",
                            "target": "xrose://local/global/settings",
                            "base_revision": settings_rev,
                            "changes": [{
                                "op": "settings.update",
                                "params": { "mcp_enabled": false }
                            }]
                        }
                    }),
                )
                .await;
            assert_eq!(forbidden["result"]["isError"], json!(true));
            assert_eq!(
                forbidden["result"]["structuredContent"]["ok"],
                json!(false)
            );
            assert_eq!(
                forbidden["result"]["structuredContent"]["error"]["code"],
                "forbidden"
            );
            assert_eq!(
                forbidden["result"]["structuredContent"]["error"]["retryable"],
                json!(false)
            );

            // 2. Test 2025-11-25: cache hints stripped on resources/read
            let mut client25 = DuplexHarness::start(paths.clone(), loaded_token.clone()).await;
            let init25 = client25
                .request(
                    1,
                    "initialize",
                    json!({
                        "protocolVersion": "2025-11-25",
                        "capabilities": {},
                        "clientInfo": { "name": "legacy-client", "version": "1.0" }
                    }),
                )
                .await;
            assert_eq!(init25["result"]["protocolVersion"], "2025-11-25");
            client25
                .send_raw(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
                .await;

            let read25 = client25
                .request(2, "resources/read", json!({ "uri": "xrose://local/status" }))
                .await;
            assert!(read25["result"]["cacheScope"].is_null());
            assert!(read25["result"]["ttlMs"].is_null());
            assert!(read25["result"]["contents"][0]["text"].is_string());
        });

        service.shutdown();
    }
}
