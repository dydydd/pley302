use std::path::PathBuf;
use std::sync::Arc;

use yingdu::guangya::{Guangya, GuangyaShared};
use yingdu::library::Library;
use yingdu::mapping::{Kind, Target};
use yingdu::resolver::{Resolver, Viewer};

#[tokio::main]
async fn main() {
    let library =
        Arc::new(Library::open(&PathBuf::from("data/library.sqlite3"), 0).expect("library"));
    let config = library
        .settings()
        .expect("read settings")
        .expect("settings");
    let source = Arc::new(Guangya::new(
        &config.guangya,
        library.clone(),
        config.server.url_reuse_seconds,
        config.server.url_share_limit,
        config.server.relist_guard_seconds,
    ));
    let drive = GuangyaShared::new(
        &config.guangya,
        source,
        library,
        &config.emby_servers[0].host,
        config.server.url_reuse_seconds,
        config.server.url_share_limit,
        config.server.relist_guard_seconds,
    );
    let target = Target {
        kind: Kind::Pickcode,
        value: "1978453338882474069".into(),
        source: "probe".into(),
    };
    let result = drive
        .resolve_for_user(
            &target,
            "Tsukimi/v26.11.1-4-g5ee5c83 - linux",
            false,
            Viewer {
                id: "2f513808a08c451dac4956cdf30f26d5",
                name: None,
                session: "probe",
            },
        )
        .await;
    match result {
        Ok(Some(url)) => {
            let short = url.split('?').next().unwrap_or(&url);
            println!("OK {short}");
        }
        Ok(None) => println!("OK none"),
        Err(err) => println!("ERR {err}"),
    }
}
