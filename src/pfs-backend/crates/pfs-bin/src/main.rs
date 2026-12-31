//! pfs 单一二进制：serve / db migrate / user create / user passwd / gc / check（架构文档 9.7）。

use clap::{Parser, Subcommand};
use pfs_api::config::Config;
use pfs_api::state::{AppState, Clock};
use pfs_api::router::build_router;
use pfs_auth::{check_password_strength, hash_password};
use pfs_core::{AuditEvent, AuditResult, PfsError, Role};
use pfs_store::{NewUser, Repository, SqliteRepo};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};

#[derive(Parser, Debug)]
#[command(name = "pfs", version, about = "Private File Storage Service")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// 启动 HTTP 服务
    Serve {
        #[arg(long, default_value = "/etc/pfs/config.toml")]
        config: String,
    },
    /// 执行数据库迁移
    Db {
        #[command(subcommand)]
        sub: DbCmd,
    },
    /// 用户管理（离线）
    User {
        #[command(subcommand)]
        sub: UserCmd,
    },
    /// 手动清理 tmp 与过期回收站
    Gc {
        #[arg(long, default_value = "/etc/pfs/config.toml")]
        config: String,
    },
    /// 对账 INV-1
    Check {
        #[arg(long, default_value = "/etc/pfs/config.toml")]
        config: String,
    },
}

#[derive(Subcommand, Debug)]
enum DbCmd {
    Migrate {
        #[arg(long, default_value = "/etc/pfs/config.toml")]
        config: String,
    },
}

#[derive(Subcommand, Debug)]
enum UserCmd {
    Create {
        #[arg(long, default_value = "/etc/pfs/config.toml")]
        config: String,
        #[arg(long)]
        username: String,
        #[arg(long, default_value = "user")]
        role: String,
        #[arg(long)]
        password: Option<String>,
        #[arg(long)]
        quota_bytes: Option<i64>,
    },
    Passwd {
        #[arg(long, default_value = "/etc/pfs/config.toml")]
        config: String,
        #[arg(long)]
        username: String,
        #[arg(long)]
        password: Option<String>,
    },
}

fn load_config(path: &str) -> Config {
    match std::fs::read_to_string(path) {
        Ok(s) => match toml::from_str::<Config>(&s) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("config parse error: {e}");
                std::process::exit(2);
            }
        },
        Err(e) => {
            eprintln!("cannot read config {path}: {e}");
            std::process::exit(2);
        }
    }
}

fn db_url(cfg: &Config) -> String {
    format!("sqlite://{}/db/pfs.db?mode=rwc", cfg.storage.root.trim_end_matches('/'))
}

/// 读取 PFS_JWT_SECRET 环境变量覆盖配置（9.2）。
fn jwt_secret(cfg: &Config) -> Vec<u8> {
    match std::env::var("PFS_JWT_SECRET") {
        Ok(s) if !s.is_empty() => s.into_bytes(),
        _ => cfg.auth.jwt_secret.as_bytes().to_vec(),
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let code = match run(cli).await {
        Ok(()) => 0,
        Err(code) => code,
    };
    std::process::exit(code);
}

async fn run(cli: Cli) -> Result<(), i32> {
    match cli.cmd {
        Cmd::Serve { config } => serve(&load_config(&config)).await,
        Cmd::Db { sub: DbCmd::Migrate { config } } => {
            let cfg = load_config(&config);
            match SqliteRepo::connect(&db_url(&cfg)).await {
                Ok(_) => {
                    println!("migrations applied");
                    Ok(())
                }
                Err(e) => {
                    eprintln!("migrate failed: {e}");
                    Err(1)
                }
            }
        }
        Cmd::User { sub } => match sub {
            UserCmd::Create { config, username, role, password, quota_bytes } => {
                let cfg = load_config(&config);
                let repo = SqliteRepo::connect(&db_url(&cfg))
                    .await
                    .map_err(|e| { eprintln!("db: {e}"); 1 })?;
                let role = Role::parse(&role).ok_or_else(|| { eprintln!("bad role"); 1 })?;
                let pw = password.unwrap_or_else(|| {
                    eprintln!("password required via --password");
                    String::new()
                });
                if pw.is_empty() {
                    return Err(1);
                }
                check_password_strength(&pw, &username, cfg.auth.password_min_len)
                    .map_err(|e| { eprintln!("{e}"); 1 })?;
                if repo.get_user_by_username(&username).await.map_err(|e| { eprintln!("{e}"); 1 })?.is_some() {
                    eprintln!("user exists");
                    return Err(1);
                }
                let hash = tokio::task::spawn_blocking(move || hash_password(&pw))
                    .await
                    .map_err(|_| 1)?
                    .map_err(|e| { eprintln!("{e}"); 1 })?;
                let uid = match repo.max_uid().await.map_err(|e| { eprintln!("{e}"); 1 })? {
                    Some(m) if m >= cfg.uid.base => m + 1,
                    _ => cfg.uid.base + 1,
                };
                let now = chrono::Utc::now();
                let user = repo
                    .create_user(NewUser {
                        username: username.clone(),
                        password_hash: hash,
                        role,
                        quota_bytes: quota_bytes.unwrap_or(cfg.quota.default_quota_bytes),
                        uid,
                        gid: uid,
                        now,
                    })
                    .await
                    .map_err(|e| { eprintln!("{e}"); 1 })?;
                // 用户根目录
                let root = cfg.user_root(uid);
                std::fs::create_dir_all(&root).map_err(|e| { eprintln!("{e}"); 1 })?;
                let c = std::ffi::CString::new(root.as_str()).unwrap();
                unsafe {
                    libc::chown(c.as_ptr(), uid, uid);
                    libc::chmod(c.as_ptr(), 0o700);
                }
                println!("created user id={} username={} role={} uid={}", user.id, user.username, user.role.as_str(), uid);
                Ok(())
            }
            UserCmd::Passwd { config, username, password } => {
                let cfg = load_config(&config);
                let repo = SqliteRepo::connect(&db_url(&cfg))
                    .await
                    .map_err(|e| { eprintln!("db: {e}"); 1 })?;
                let u = repo
                    .get_user_by_username(&username)
                    .await
                    .map_err(|e| { eprintln!("{e}"); 1 })?
                    .ok_or_else(|| { eprintln!("user not found"); 1 })?;
                let pw = password.ok_or_else(|| { eprintln!("--password required"); 1 })?;
                check_password_strength(&pw, &username, cfg.auth.password_min_len)
                    .map_err(|e| { eprintln!("{e}"); 1 })?;
                let hash = tokio::task::spawn_blocking(move || hash_password(&pw))
                    .await
                    .map_err(|_| 1)?
                    .map_err(|e| { eprintln!("{e}"); 1 })?;
                repo.update_user(
                    u.id,
                    pfs_store::UserPatch {
                        password_hash: Some(hash),
                        bump_token_version: true,
                        now: Some(chrono::Utc::now()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|e| { eprintln!("{e}"); 1 })?;
                println!("password updated for {}", username);
                Ok(())
            }
        },
        Cmd::Gc { config } => {
            let cfg = load_config(&config);
            let removed = pfs_fs::gc_tmp_dir(
                &cfg.storage.tmp_dir,
                std::time::Duration::from_secs(cfg.gc.tmp_max_age_secs),
                &[],
            )
            .map_err(|e| { eprintln!("gc: {e}"); 1 })?;
            println!("gc removed {removed} file(s)");
            Ok(())
        }
        Cmd::Check { config } => {
            let cfg = load_config(&config);
            let repo = SqliteRepo::connect(&db_url(&cfg))
                .await
                .map_err(|e| { eprintln!("db: {e}"); 1 })?;
            let diffs = repo.reconcile_inv1().await.map_err(|e| { eprintln!("{e}"); 1 })?;
            if diffs.is_empty() {
                println!("INV-1 ok: no discrepancy");
                Ok(())
            } else {
                for (id, used, reserved) in &diffs {
                    eprintln!("INV-1 mismatch user_id={id} used_bytes={used} sum_reservations={reserved}");
                }
                Err(1)
            }
        }
    }
}

async fn serve(cfg: &Config) -> Result<(), i32> {
    // 启动自检（AA-03）：euid==0、数据目录可写
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("pfs must run as root (needs setuid for privilege drop)");
        return Err(3);
    }
    let _ = std::fs::create_dir_all(&cfg.storage.data_dir).map_err(|e| { eprintln!("data dir: {e}"); 3 })?;
    let _ = std::fs::create_dir_all(&cfg.storage.tmp_dir).map_err(|e| { eprintln!("tmp dir: {e}"); 3 })?;
    let secret = jwt_secret(cfg);
    let jwt = pfs_auth::JwtIssuer::new(secret, cfg.auth.jwt_ttl_secs)
        .map_err(|e| { eprintln!("{e}"); 3 })?;

    let repo = SqliteRepo::connect(&db_url(cfg))
        .await
        .map_err(|e| { eprintln!("db: {e}"); 1 })?;
    // 崩溃恢复：释放超时预占（6.4）
    let now = chrono::Utc::now();
    if let Ok(n) = repo.release_expired_reservations(now).await {
        if n > 0 {
            tracing::warn!(released = n, "released expired quota reservations on startup");
        }
    }

    let state = Arc::new(AppState {
        repo: Arc::new(repo) as Arc<dyn Repository>,
        jwt,
        cfg: cfg.clone(),
        clock: Arc::new(chrono::Utc::now) as Clock,
        upload_global: Arc::new(Semaphore::new(cfg.limits.max_concurrent_uploads_global)),
        upload_per_user: Mutex::new(std::collections::HashMap::new()),
    });

    let app = build_router(state);
    let addr: SocketAddr = cfg.server.listen.parse().map_err(|e| {
        eprintln!("bad listen addr: {e}");
        2
    })?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| { eprintln!("bind: {e}"); 1 })?;
    tracing::info!(listen = %addr, "pfs listening");
    // 优雅退出（AA-20）：收到 SIGTERM/SIGINT 后停止接收新连接，等待在途请求结束。
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| { eprintln!("serve: {e}"); 1 })?;
    tracing::info!("pfs stopped gracefully");
    Ok(())
}

/// 等待 SIGTERM（systemd stop）或 SIGINT（Ctrl-C）。
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[allow(dead_code)]
fn _unused(_: PfsError, _: AuditEvent, _: AuditResult) {}
