//! Yingdu, the Emby and Jellyfin media gateway.

use std::path::PathBuf;
use std::sync::Arc;

use tracing_subscriber::prelude::*;
use yingdu::admin;
use yingdu::config::{Config, MediaServerKind, env_setting};

fn config_path() -> PathBuf {
    if let Some(path) = std::env::args().nth(1) {
        return PathBuf::from(path);
    }
    if let Some(path) = env_setting("CONFIG") {
        return PathBuf::from(path);
    }
    PathBuf::from("config.yaml")
}

#[tokio::main]
async fn main() {
    let console_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    yingdu::logs::subscriber(console_filter).init();

    let path = config_path();
    let config = match Config::load(&path) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("读取配置失败: {err}");
            std::process::exit(1);
        }
    };
    for server in &config.emby_servers {
        if server.kind() == MediaServerKind::RetiredPley {
            tracing::warn!(server = %server.name, port = server.proxy_port, "Pley 线路已停用，请在管理控制台替换上游");
        }
    }
    let host = config.server.host.clone();
    let admin_port = config.server.admin_port;

    let runtime: Arc<admin::Runtime> = match admin::Runtime::new(path, config) {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("数据库启动失败: {err}");
            std::process::exit(1);
        }
    };
    if let Err(err) = runtime.start().await {
        eprintln!("启动失败: {err}");
        std::process::exit(1);
    }

    let address = format!("{host}:{admin_port}");
    let listener = match tokio::net::TcpListener::bind(&address).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("管理面板 {address} 监听失败: {err}");
            std::process::exit(1);
        }
    };
    runtime.start_media_automation();
    tracing::info!("Yingdu admin panel on {address}");
    let app = admin::app(runtime.clone());
    if let Err(err) = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
    {
        eprintln!("管理面板退出: {err}");
    }
}
