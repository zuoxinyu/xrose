use std::future::Future;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use interprocess::local_socket::{ListenerOptions, Stream, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::error::{McpError, McpErrorCode, McpResult};
use super::grants::MAX_IPC_PAYLOAD_BYTES;
use super::owner::{OwnerMeta, build_owner_meta, count_live_instances, peer_matches_current_user};
use crate::paths::AppPaths;

const MAX_CONCURRENT_CONNECTIONS: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcRequest {
    pub token: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<McpError>,
}

impl IpcResponse {
    pub fn success(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn failure(err: McpError) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(err),
        }
    }
}

pub struct McpIpcServer {
    paths: AppPaths,
    stopping: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl McpIpcServer {
    pub fn start<F, Fut>(
        paths: AppPaths,
        rt: tokio::runtime::Handle,
        dispatcher: F,
    ) -> crate::Result<Self>
    where
        F: Fn(IpcRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = IpcResponse> + Send + 'static,
    {
        #[cfg(windows)]
        let name = {
            use interprocess::local_socket::GenericNamespaced;
            super::owner::windows_pipe_name(&paths)
                .to_ns_name::<GenericNamespaced>()
                .map_err(|e| crate::Error::other(format!("构建 MCP 管道名称失败：{e}")))?
        };
        #[cfg(unix)]
        let sock_path = super::owner::unix_socket_path(&paths)?;
        #[cfg(unix)]
        let name = {
            use interprocess::local_socket::GenericFilePath;
            sock_path
                .clone()
                .to_fs_name::<GenericFilePath>()
                .map_err(|e| crate::Error::other(format!("构建 MCP socket 名称失败：{e}")))?
        };

        let options = ListenerOptions::new().name(name);
        #[cfg(unix)]
        let options = options.try_overwrite(true);
        #[cfg(windows)]
        let options = {
            use interprocess::os::windows::local_socket::ListenerOptionsExt;
            options.security_descriptor(crate::system::privilege::mcp_security_descriptor()?)
        };

        let listener = options
            .create_sync()
            .map_err(|e| crate::Error::other(format!("启动 MCP 本地服务失败：{e}")))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
        }

        build_owner_meta(&paths).write(&paths)?;

        let stopping = Arc::new(AtomicBool::new(false));
        let stop_flag = stopping.clone();
        let active = Arc::new(AtomicUsize::new(0));
        let dispatcher = Arc::new(dispatcher);
        let thread_paths = paths.clone();

        let join = std::thread::Builder::new()
            .name("xrose-mcp-ipc".into())
            .spawn(move || {
                for connection in listener {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = connection else {
                        if stop_flag.load(Ordering::Acquire) {
                            break;
                        }
                        continue;
                    };
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    if active.load(Ordering::Acquire) >= MAX_CONCURRENT_CONNECTIONS {
                        let mut stream = stream;
                        let _ = write_frame(
                            &mut stream,
                            &IpcResponse::failure(McpError::rate_limited(
                                "MCP 本地服务并发连接已达上限，请稍后重试",
                            )),
                        );
                        continue;
                    }
                    active.fetch_add(1, Ordering::AcqRel);
                    let active_guard = ActiveGuard(active.clone());
                    let rt = rt.clone();
                    let dispatcher = dispatcher.clone();
                    let _ = std::thread::Builder::new()
                        .name("xrose-mcp-conn".into())
                        .spawn(move || {
                            let _guard = active_guard;
                            handle_client_stream(stream, rt, dispatcher.as_ref());
                        });
                }
                OwnerMeta::remove(&thread_paths);
                #[cfg(unix)]
                let _ = std::fs::remove_file(&sock_path);
            })
            .map_err(|e| crate::Error::other(format!("无法创建 MCP 监听线程：{e}")))?;

        Ok(Self {
            paths,
            stopping,
            handle: Some(join),
        })
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if self.stopping.swap(true, Ordering::AcqRel) {
            return;
        }
        // Wake the blocking `accept()` loop cleanly.
        let _ = connect_endpoint(&self.paths);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        OwnerMeta::remove(&self.paths);
        #[cfg(unix)]
        if let Ok(path) = super::owner::unix_socket_path(&self.paths) {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for McpIpcServer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

struct ActiveGuard(Arc<AtomicUsize>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn handle_client_stream<F, Fut>(mut stream: Stream, rt: tokio::runtime::Handle, dispatcher: &F)
where
    F: Fn(IpcRequest) -> Fut + Send + Sync,
    Fut: Future<Output = IpcResponse> + Send + 'static,
{
    let _ = stream.set_recv_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_send_timeout(Some(Duration::from_secs(10)));
    if !authorize_stream(&stream) {
        let _ = write_frame(
            &mut stream,
            &IpcResponse::failure(McpError::unauthorized("MCP 本地连接仅允许当前用户进程")),
        );
        return;
    }
    let req: IpcRequest = match read_frame(&mut stream) {
        Ok(req) => req,
        Err(err) => {
            let _ = write_frame(&mut stream, &IpcResponse::failure(err));
            return;
        }
    };
    let resp = rt.block_on(dispatcher(req));
    let _ = write_frame(&mut stream, &resp);
}

fn authorize_stream(stream: &Stream) -> bool {
    match stream.peer_creds() {
        Ok(creds) => {
            #[cfg(unix)]
            let euid = creds.euid();
            #[cfg(not(unix))]
            let euid = None;
            peer_matches_current_user(creds.pid().map(|p| p as u32), euid)
        }
        Err(_) => false,
    }
}

fn connect_endpoint(paths: &AppPaths) -> std::io::Result<Stream> {
    #[cfg(windows)]
    {
        use interprocess::local_socket::GenericNamespaced;
        let name = super::owner::windows_pipe_name(paths).to_ns_name::<GenericNamespaced>()?;
        Stream::connect(name)
    }
    #[cfg(unix)]
    {
        use interprocess::local_socket::GenericFilePath;
        let sock_path = super::owner::unix_socket_path(paths)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
        let name = sock_path.to_fs_name::<GenericFilePath>()?;
        Stream::connect(name)
    }
}

pub struct McpIpcClient;

impl McpIpcClient {
    pub async fn call(
        paths: AppPaths,
        token: String,
        method: String,
        params: Value,
    ) -> McpResult<Value> {
        tokio::task::spawn_blocking(move || Self::call_blocking(&paths, &token, &method, params))
            .await
            .map_err(|e| McpError::internal(format!("MCP 本地调用任务异常：{e}")))?
    }

    pub fn call_blocking(
        paths: &AppPaths,
        token: &str,
        method: &str,
        params: Value,
    ) -> McpResult<Value> {
        let live = count_live_instances(paths);
        if live > 1 {
            return Err(McpError::owner_conflict(
                "当前数据目录存在多个运行中的 Xrose 实例，无法唯一路由 MCP 请求；请退出多余实例",
            ));
        }

        let deadline = Instant::now() + Duration::from_millis(250);
        let mut stream = loop {
            match connect_endpoint(paths) {
                Ok(s) => break s,
                Err(_) if Instant::now() < deadline && OwnerMeta::read(paths).is_some() => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    return Err(McpError::owner_unavailable(
                        "Xrose 主程序未运行或尚未开启 MCP 本地服务；请在 Xrose「设置 → MCP」中启用后再试",
                    ));
                }
            }
        };

        let _ = stream.set_recv_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_send_timeout(Some(Duration::from_secs(10)));
        if !authorize_stream(&stream) {
            return Err(McpError::unauthorized(
                "拒绝连接到非当前用户拥有的本地 MCP 服务端点",
            ));
        }

        let req = IpcRequest {
            token: token.to_string(),
            method: method.to_string(),
            params,
        };
        write_frame(&mut stream, &req)?;
        let resp: IpcResponse = read_frame(&mut stream)?;
        if resp.ok {
            Ok(resp.result.unwrap_or(Value::Null))
        } else {
            Err(resp.error.unwrap_or_else(|| {
                McpError::new(McpErrorCode::InternalError, "未知的 MCP 服务端错误")
            }))
        }
    }
}

fn read_frame<T: for<'de> Deserialize<'de>>(stream: &mut Stream) -> McpResult<T> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .map_err(|e| McpError::internal(format!("读取 MCP 本地消息头失败：{e}")))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_IPC_PAYLOAD_BYTES {
        return Err(McpError::payload_too_large(format!(
            "MCP 本地消息大小（{len} 字节）超出上限（{MAX_IPC_PAYLOAD_BYTES} 字节）"
        )));
    }
    let mut buf = vec![0u8; len];
    stream
        .read_exact(&mut buf)
        .map_err(|e| McpError::internal(format!("读取 MCP 本地消息体失败：{e}")))?;
    serde_json::from_slice(&buf)
        .map_err(|e| McpError::invalid_request(format!("MCP 本地消息 JSON 无效：{e}")))
}

fn write_frame<T: Serialize>(stream: &mut Stream, value: &T) -> McpResult<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|e| McpError::internal(format!("序列化 MCP 本地消息失败：{e}")))?;
    if bytes.len() > MAX_IPC_PAYLOAD_BYTES {
        return Err(McpError::payload_too_large(format!(
            "MCP 本地响应大小（{} 字节）超出上限（{MAX_IPC_PAYLOAD_BYTES} 字节）",
            bytes.len()
        )));
    }
    let len = (bytes.len() as u32).to_be_bytes();
    stream
        .write_all(&len)
        .and_then(|_| stream.write_all(&bytes))
        .and_then(|_| stream.flush())
        .map_err(|e| McpError::internal(format!("写入 MCP 本地消息失败：{e}")))
}
