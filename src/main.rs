//! my-tty：用 Rust 重写的单二进制 Web 终端。
mod assets;
mod auth;
mod config;
mod fs;
mod http;
mod listener;
mod pty;
mod ssh;
mod terminal;
mod util;
mod ws;

use axum::routing::get;
use axum::serve::ListenerExt;
use axum::Router;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

fn print_help() {
    print!("{}", config::USAGE);
}

fn make_password() -> String {
    util::hex_lower(&util::random_bytes::<12>())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

async fn run(cfg: config::Config) -> std::io::Result<()> {
    let cfg = Arc::new(cfg);
    let auth = Arc::new(auth::Auth::new(
        cfg.password.as_deref().unwrap_or(""),
        cfg.session_ttl_days,
        cfg.session_idle_hours,
    ));
    let assets = Arc::new(assets::Assets::prepare());
    let manager = terminal::Manager::new(cfg.clone(), auth.clone());
    let state = http::AppState {
        cfg: cfg.clone(),
        auth: auth.clone(),
        assets,
        manager: manager.clone(),
    };

    let app = Router::new()
        .route("/ws", get(ws::handler))
        .fallback(http::fallback)
        .with_state(state)
        .layer(axum::middleware::from_fn(http::security_middleware));

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let tcp = tokio::net::TcpListener::bind(&addr).await?;
    let listener = listener::LimitedListener::new(tcp, cfg.max_tcp_connections).tap_io(|_| {});
    eprintln!(
        "my-tty 监听 http://{}:{}  shell={}  登录={}天/{}h  TCP连接上限={}  终端上限={}  保持={}分钟（0=不限）",
        cfg.host,
        cfg.port,
        cfg.shell,
        cfg.session_ttl_days,
        cfg.session_idle_hours,
        cfg.max_tcp_connections,
        cfg.max_terminals,
        cfg.pty_idle_minutes
    );

    let maint_auth = auth.clone();
    let maint_manager = manager.clone();
    let maint = tokio::spawn(async move {
        let mut ticks: u32 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            maint_manager.sweep();
            maint_manager.enforce_auth();
            ticks = ticks.wrapping_add(1);
            if ticks % 60 == 0 {
                maint_auth.sweep();
            }
        }
    });

    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let serve = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = shutdown_rx.wait_for(|v| *v).await;
    });
    let serve_fut = async move { serve.await };
    tokio::pin!(serve_fut);
    let signal_fut = async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    };
    tokio::pin!(signal_fut);
    let result = tokio::select! {
        res = &mut serve_fut => res,
        _ = &mut signal_fut => {
            eprintln!("正在退出：回收 shell…");
            maint.abort();
            let _ = tokio::time::timeout(Duration::from_secs(5), manager.shutdown()).await;
            match tokio::time::timeout(Duration::from_secs(2), &mut serve_fut).await {
                Ok(r) => r,
                Err(_) => Ok(()),
            }
        }
    };
    maint.abort();
    eprintln!("已退出");
    result
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    for arg in args.iter().skip(1) {
        if arg == "-h" || arg == "--help" {
            print_help();
            return;
        }
        if arg == "--version" {
            println!("my-tty {}", config::VERSION);
            return;
        }
    }
    let check_config = args.iter().skip(1).any(|a| a == "--check-config");
    let mut cfg = match config::Config::parse() {
        Ok(c) => c,
        Err(config::ConfigError::Help) => {
            print_help();
            return;
        }
        Err(e) => {
            eprintln!("配置错误: {}\n\n{}", e.describe(), config::USAGE);
            std::process::exit(2);
        }
    };
    if check_config {
        println!(
            "配置检查通过: host={} port={} login={}d/{}h max_tcp_connections={} max_terminals={} pty_idle={}m",
            cfg.host,
            cfg.port,
            cfg.session_ttl_days,
            cfg.session_idle_hours,
            cfg.max_tcp_connections,
            cfg.max_terminals,
            cfg.pty_idle_minutes
        );
        return;
    }
    if cfg.password.is_none() {
        let pw = make_password();
        eprintln!("未配置密码，本次启动使用随机密码: {pw}\n（重启会更换；请用 --password 或配置文件固定）");
        cfg.password = Some(pw);
    }
    if let Err(e) = run(cfg).await {
        eprintln!("启动失败: {e}");
        std::process::exit(1);
    }
}
