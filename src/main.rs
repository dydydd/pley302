//! Yingdu, the Emby and Jellyfin media gateway.

use std::path::PathBuf;
use std::process::ExitCode;

use tracing_subscriber::prelude::*;
use yingdu::admin;
use yingdu::config::{MediaServerKind, env_setting};

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let database = env_setting("DATABASE").map(PathBuf::from);
    let legacy_path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .or_else(|| env_setting("CONFIG").map(PathBuf::from));
    let runtime = admin::Runtime::open(database.as_deref(), legacy_path.as_deref())
        .map_err(|err| format!("数据库启动失败: {err}"))?;
    let config = runtime.config();
    let console_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(&config.server.log_level));
    yingdu::logs::subscriber(console_filter).init();

    for server in &config.emby_servers {
        if server.kind() == MediaServerKind::RetiredPley {
            tracing::warn!(server = %server.name, port = server.proxy_port, "Pley 线路已停用，请在管理控制台替换上游");
        }
    }
    let address = config.server.bind_address(config.server.admin_port);
    let listener = tokio::net::TcpListener::bind(&address)
        .await
        .map_err(|err| format!("管理面板 {address} 监听失败: {err}"))?;
    runtime
        .start()
        .await
        .map_err(|err| format!("启动失败: {err}"))?;
    if let Some(code) = runtime.setup_code() {
        eprintln!(
            "请打开管理端口 {} 上的 /setup 创建管理员。",
            config.server.admin_port
        );
        // Keep the setup code in the operator's terminal, outside the panel log stream.
        eprintln!("初始化码：{code}");
    }

    runtime.start_media_automation();
    runtime.start_token_refresh();
    tracing::info!("Yingdu admin panel on {address}");
    axum::serve(listener, admin::app(runtime))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .map_err(|err| format!("管理面板退出: {err}"))
}
