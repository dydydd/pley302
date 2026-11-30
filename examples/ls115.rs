//! List what 115 holds at a path: `cargo run --example ls115 -- config.yaml "/媒体库/电影"`

use driver115::{Client, driver};
use pley302::config::Config;

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let config_path = args.next().unwrap_or_else(|| "config.yaml".into());
    let path = args.next().unwrap_or_else(|| "/".into());
    let config = match Config::load(config_path.as_ref()) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    };

    let client = Client::new(&config.p115.cookie);
    let cid = if path.trim_matches('/').is_empty() {
        "0".to_string()
    } else {
        match driver::resolve_path(&client, &path).await {
            Ok(item) if item.is_dir => item.id,
            Ok(item) => {
                println!("file {} {} {} 字节", item.id, item.name, item.size);
                return;
            }
            Err(err) => {
                eprintln!("失败: {err}");
                std::process::exit(1);
            }
        }
    };

    match driver::list_files(&client, &cid).await {
        Ok(items) => {
            println!("{path} ({} 项)", items.len());
            for item in items {
                let kind = if item.is_dir { "dir " } else { "file" };
                let code = item.pickcode.as_deref().unwrap_or("-");
                println!("  {kind} {:<70} {code}", item.name);
            }
        }
        Err(err) => {
            eprintln!("失败: {err}");
            std::process::exit(1);
        }
    }
}
