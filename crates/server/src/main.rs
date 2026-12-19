//! AIDB Server - Main entry point
//!
//! AI-Native Database server with REST API.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use tokio_rustls::TlsAcceptor;
use tracing::{error, info, warn, Level};
use tracing_subscriber::FmtSubscriber;

use aidb_api::embedding::ServiceEmbedder;
use aidb_api::{
    bootstrap_admin, create_router_with_options, parse_cors_origins, AdminBootstrap, AppState,
    RouterOptions,
};
use aidb_memory::{spawn_cleanup, spawn_wal_checkpoints, MemoryLayer, MemoryStoreConfig};
use aidb_server::data::{collect_stats, export_memories, import_memories};
use aidb_server::tls::load_tls_config;
use aidb_storage::{default_server_data_dir, resolve_data_dir_from_env, BackupManager};

/// AIDB - AI-Native Database
#[derive(Parser)]
#[command(name = "aidb")]
#[command(author, version, about, long_about = None)]
struct Cli {
    /// Data directory [default: $AIDB_DATA_DIR, else ~/.aidb/server; an existing ./data from
    /// older versions is kept while ~/.aidb/server does not exist]
    #[arg(short, long)]
    data_dir: Option<PathBuf>,

    /// Log level
    #[arg(short, long, default_value = "info")]
    log_level: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the server
    Start {
        /// Host to bind to
        #[arg(short = 'H', long, default_value = "127.0.0.1")]
        host: String,

        /// Port to bind to
        #[arg(short, long, default_value = "8080")]
        port: u16,

        /// TLS certificate file (PEM format)
        #[arg(long)]
        tls_cert: Option<PathBuf>,

        /// TLS private key file (PEM format)
        #[arg(long)]
        tls_key: Option<PathBuf>,

        /// Directory containing the web UI static files
        #[arg(long)]
        ui_dir: Option<PathBuf>,

        /// Origin allowed to call the API from a browser page on another origin, such as
        /// http://localhost:5173. Repeat for several; `*` allows any. Adds to the
        /// comma-separated AIDB_CORS_ORIGINS. Without either, only same-origin pages can call it.
        #[arg(long = "cors-origin", value_name = "ORIGIN")]
        cors_origins: Vec<String>,

        /// Seconds between runs of the expiry cleanup, which permanently removes expired
        /// memories (and soft-deleted ones after their 30-day retention). 0 disables it.
        /// Defaults to AIDB_CLEANUP_INTERVAL_SECS, or 3600.
        #[arg(long, value_name = "SECONDS")]
        cleanup_interval: Option<u64>,

        /// Seconds between WAL checkpoints, which let startup skip replayed history and
        /// delete old WAL segments. 0 disables them. Defaults to
        /// AIDB_WAL_CHECKPOINT_INTERVAL_SECS, or 3600.
        #[arg(long, value_name = "SECONDS")]
        wal_checkpoint_interval: Option<u64>,

        /// Hours of sealed WAL segments to keep for point-in-time recovery. Defaults to
        /// AIDB_WAL_RETENTION_HOURS, or 24.
        #[arg(long, value_name = "HOURS")]
        wal_retention_hours: Option<u64>,

        /// Days to keep audit log entries: older ones are deleted at startup and then every
        /// hour. 0 keeps every entry. Defaults to AIDB_AUDIT_RETENTION_DAYS, or 90.
        #[arg(long, value_name = "DAYS")]
        audit_retention_days: Option<u64>,

        /// Embedding model as provider/model (openai/text-embedding-3-small,
        /// cohere/embed-english-v3.0, voyage/voyage-3, or mock/<dimensions> for testing).
        /// New text memories are embedded, and vector search, recall and SIMILAR_TO work.
        /// The key comes from AIDB_EMBEDDING_API_KEY, else OPENAI_API_KEY, COHERE_API_KEY or
        /// VOYAGE_API_KEY. Defaults to AIDB_EMBEDDING_MODEL; without either, no embeddings.
        #[arg(long, value_name = "PROVIDER/MODEL")]
        embedding_model: Option<String>,
    },

    /// Initialize a new database
    Init,

    /// Show database status: memory, scope and agent counts (works while the server runs)
    Status,

    /// Show detailed statistics: memories per scope and modality, deleted and expired
    /// memories, scopes, agents, policies, audit entries, WAL and disk use. Opens the store
    /// read-only, so it works while the server runs.
    Stats,

    /// Write memories as JSON Lines (one memory object per line) for `aidb import`. Opens the
    /// store read-only, so it works while the server runs.
    Export {
        /// File to write; standard output if omitted
        #[arg(short, long)]
        output: Option<PathBuf>,

        /// Only memories in this scope ("global" or a scope id); repeat for several
        #[arg(short, long = "scope", value_name = "SCOPE")]
        scopes: Vec<String>,

        /// Include soft-deleted and expired memories
        #[arg(long)]
        include_deleted: bool,
    },

    /// Store memories from a file written by `aidb export` (JSON Lines) or a JSON array of
    /// memory objects. Memories keep their ids; scopes must exist first. Stop the server
    /// before importing.
    Import {
        /// File to read
        #[arg(short, long)]
        file: PathBuf,

        /// Replace memories whose id already exists (default: leave them)
        #[arg(long)]
        replace: bool,
    },

    /// Run a query
    Query {
        /// Query string
        query: String,
    },

    /// Create a backup of the database
    Backup {
        /// Output path for the backup file
        #[arg(short, long)]
        output: PathBuf,
    },

    /// Restore database from a backup file
    Restore {
        /// Path to the backup file
        #[arg(short, long)]
        input: PathBuf,

        /// Replace a data directory that is not empty. Its current contents are moved to
        /// <data-dir>.pre-restore-<timestamp>, not deleted; remove that copy once you are sure
        #[arg(short, long, default_value = "false")]
        force: bool,
    },

    /// Verify a backup file is valid
    VerifyBackup {
        /// Path to the backup file
        #[arg(short, long)]
        input: PathBuf,
    },

    /// Point-in-Time Recovery: restore to a specific timestamp
    RestorePitr {
        /// Path to the backup file
        #[arg(short, long)]
        backup: PathBuf,

        /// WAL to replay after the backup: a data directory (its wal subdirectory is used,
        /// and it may be the directory being restored) or a directory of WAL segments
        #[arg(short, long)]
        wal_source: PathBuf,

        /// Target timestamp (RFC 3339 format, e.g., "2025-12-08T10:30:00Z")
        /// or Unix milliseconds
        #[arg(short, long)]
        timestamp: String,

        /// Replace a data directory that is not empty. Its current contents are moved to
        /// <data-dir>.pre-restore-<timestamp>, not deleted; remove that copy once you are sure
        #[arg(short, long, default_value = "false")]
        force: bool,
    },

    /// Checkpoint the WAL and delete segments older than the retention period. The server
    /// does this periodically; stop it before running this command.
    WalCheckpoint {
        /// Keep sealed WAL segments written in the last this many hours, for point-in-time
        /// recovery from a backup
        #[arg(long, default_value_t = DEFAULT_WAL_RETENTION_HOURS)]
        retention_hours: u64,
    },

    /// Find and fix rows orphaned by early versions: agents without a private scope, memories
    /// in scopes the scope store does not know, and MCP entities left in old per-session
    /// scopes. A dry run unless --apply is given. Stop the server and aidb-mcp first: RocksDB
    /// lets only one process open a store.
    Repair {
        /// Make the changes (without it, only report them)
        #[arg(long)]
        apply: bool,

        /// The MCP server's data directory [default: ~/.aidb/mcp, or its old default if only
        /// that exists]
        #[arg(long, value_name = "DIR")]
        mcp_dir: Option<PathBuf>,

        /// Leave the MCP store alone
        #[arg(long)]
        skip_mcp: bool,
    },

    /// Show WAL statistics (useful for PITR planning)
    WalInfo {
        /// Directory containing WAL files (defaults to data_dir/wal)
        #[arg(short, long)]
        wal_dir: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() {
    // Print errors with Display (a readable message) rather than Debug, and exit non-zero
    if let Err(err) = run(Cli::parse()).await {
        eprintln!("Error: {}", err);
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    // Setup logging
    let log_level = match cli.log_level.to_lowercase().as_str() {
        "trace" => Level::TRACE,
        "debug" => Level::DEBUG,
        "info" => Level::INFO,
        "warn" => Level::WARN,
        "error" => Level::ERROR,
        _ => Level::INFO,
    };

    let subscriber = FmtSubscriber::builder()
        .with_max_level(log_level)
        .with_target(false)
        .finish();

    tracing::subscriber::set_global_default(subscriber)?;

    // --data-dir, else AIDB_DATA_DIR, else ~/.aidb/server (or the old ./data if only it exists)
    let resolved = resolve_data_dir_from_env(
        cli.data_dir.clone(),
        default_server_data_dir(),
        &[PathBuf::from("./data")],
    );
    if let Some(notice) = &resolved.notice {
        warn!("{}", notice);
    }
    let data_dir = resolved.path;

    match cli.command {
        Commands::Start {
            host,
            port,
            tls_cert,
            tls_key,
            ui_dir,
            cors_origins,
            cleanup_interval,
            wal_checkpoint_interval,
            wal_retention_hours,
            audit_retention_days,
            embedding_model,
        } => {
            let embedder = embedder_from(embedding_model)?;
            let maintenance = Maintenance {
                cleanup_interval: setting(
                    cleanup_interval,
                    "AIDB_CLEANUP_INTERVAL_SECS",
                    DEFAULT_CLEANUP_INTERVAL_SECS,
                )?,
                wal_checkpoint_interval: setting(
                    wal_checkpoint_interval,
                    "AIDB_WAL_CHECKPOINT_INTERVAL_SECS",
                    DEFAULT_WAL_CHECKPOINT_INTERVAL_SECS,
                )?,
                wal_retention_hours: setting(
                    wal_retention_hours,
                    "AIDB_WAL_RETENTION_HOURS",
                    DEFAULT_WAL_RETENTION_HOURS,
                )?,
                audit_retention_days: setting(
                    audit_retention_days,
                    "AIDB_AUDIT_RETENTION_DAYS",
                    DEFAULT_AUDIT_RETENTION_DAYS,
                )?,
            };
            let mut origins = std::env::var("AIDB_CORS_ORIGINS").unwrap_or_default();
            for origin in cors_origins {
                origins.push(',');
                origins.push_str(&origin);
            }
            let options = RouterOptions {
                ui_dir,
                cors_origins: parse_cors_origins(&origins)?,
                ..RouterOptions::default()
            };
            let address = format!("{}:{}", host, port);
            start_server(
                &data_dir,
                &address,
                (tls_cert, tls_key),
                options,
                maintenance,
                embedder,
            )
            .await?;
        }
        Commands::Init => {
            init_database(&data_dir).await?;
        }
        Commands::Status => {
            show_status(&data_dir)?;
        }
        Commands::Stats => {
            show_stats(&data_dir)?;
        }
        Commands::Export {
            output,
            scopes,
            include_deleted,
        } => {
            run_export(&data_dir, output.as_deref(), &scopes, include_deleted)?;
        }
        Commands::Import { file, replace } => {
            run_import(&data_dir, &file, replace).await?;
        }
        Commands::Query { query } => {
            run_query(&data_dir, &query).await?;
        }
        Commands::Backup { output } => {
            create_backup(&data_dir, &output)?;
        }
        Commands::Restore { input, force } => {
            restore_backup(&data_dir, &input, force)?;
        }
        Commands::VerifyBackup { input } => {
            verify_backup(&input)?;
        }
        Commands::RestorePitr {
            backup,
            wal_source,
            timestamp,
            force,
        } => {
            restore_pitr(&data_dir, &backup, &wal_source, &timestamp, force).await?;
        }
        Commands::WalCheckpoint { retention_hours } => {
            wal_checkpoint(&data_dir, retention_hours).await?;
        }
        Commands::Repair {
            apply,
            mcp_dir,
            skip_mcp,
        } => {
            let mcp_dir = (!skip_mcp).then(|| {
                // The MCP store's own default, not AIDB_DATA_DIR (which names this store)
                aidb_storage::resolve_data_dir(
                    mcp_dir,
                    None,
                    aidb_storage::default_mcp_data_dir(),
                    &aidb_mcp::legacy_data_dirs(),
                )
                .path
            });
            run_repair(&data_dir, mcp_dir.as_deref(), apply).await?;
        }
        Commands::WalInfo { wal_dir } => {
            show_wal_info(&data_dir, wal_dir.as_deref())?;
        }
    }

    Ok(())
}

/// Default seconds between expiry cleanup runs
const DEFAULT_CLEANUP_INTERVAL_SECS: u64 = 3600;

/// Default days of audit log kept
const DEFAULT_AUDIT_RETENTION_DAYS: u64 = 90;

/// How often old audit entries are deleted
const AUDIT_RETENTION_INTERVAL: Duration = Duration::from_secs(3600);

/// Time a client gets to send a request's headers, on a new or a kept-alive connection
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Time a client gets to complete the TLS handshake
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long shutdown waits for requests in flight
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The embedding provider from --embedding-model or AIDB_EMBEDDING_MODEL, if any
fn embedder_from(model: Option<String>) -> Result<Option<ServiceEmbedder>, String> {
    let Some(spec) = model.or_else(|| std::env::var("AIDB_EMBEDDING_MODEL").ok()) else {
        return Ok(None);
    };
    let spec = spec.trim().to_string();
    if spec.is_empty() {
        return Ok(None);
    }
    let provider_key = match spec.split('/').next().unwrap_or("").to_lowercase().as_str() {
        "openai" => "OPENAI_API_KEY",
        "cohere" => "COHERE_API_KEY",
        "voyage" | "voyageai" => "VOYAGE_API_KEY",
        _ => "",
    };
    let key = std::env::var("AIDB_EMBEDDING_API_KEY")
        .ok()
        .filter(|k| !k.is_empty())
        .or_else(|| std::env::var(provider_key).ok())
        .unwrap_or_default();
    ServiceEmbedder::from_spec(&spec, &key)
        .map(Some)
        .map_err(|e| format!("Embedding model {:?}: {}", spec, e))
}

/// Background maintenance the server runs
struct Maintenance {
    /// Seconds between expiry cleanups (0: off)
    cleanup_interval: u64,
    /// Seconds between WAL checkpoints (0: off)
    wal_checkpoint_interval: u64,
    /// Hours of sealed WAL segments kept
    wal_retention_hours: u64,
    /// Days of audit log kept (0: all)
    audit_retention_days: u64,
}

/// A numeric setting: the command-line value, else the environment variable, else `default`
fn setting(value: Option<u64>, env: &str, default: u64) -> Result<u64, String> {
    match value {
        Some(value) => Ok(value),
        None => match std::env::var(env) {
            Ok(text) => text
                .trim()
                .parse()
                .map_err(|_| format!("{} is not a number: {:?}", env, text)),
            Err(_) => Ok(default),
        },
    }
}

async fn start_server(
    data_dir: &PathBuf,
    address: &str,
    (tls_cert, tls_key): (Option<PathBuf>, Option<PathBuf>),
    options: RouterOptions,
    maintenance: Maintenance,
    embedder: Option<ServiceEmbedder>,
) -> Result<(), Box<dyn std::error::Error>> {
    info!("Starting AIDB server...");

    // Check the TLS files before touching any data
    let tls_acceptor = match (tls_cert, tls_key) {
        (Some(cert_path), Some(key_path)) => {
            info!("Certificate: {:?}", cert_path);
            info!("Private key: {:?}", key_path);
            let tls_config = load_tls_config(&cert_path, &key_path)?;
            Some(TlsAcceptor::from(Arc::new(tls_config)))
        }
        (None, None) => None,
        _ => {
            return Err("Both --tls-cert and --tls-key must be provided for TLS".into());
        }
    };
    let addr: SocketAddr = address.parse()?;

    // Ensure data directory exists
    std::fs::create_dir_all(data_dir)?;

    // Initialize memory layer with data directory; the vector index takes the embedding
    // provider's dimensions
    let mut config = MemoryStoreConfig::new(data_dir);
    if let Some(embedder) = &embedder {
        config = config.with_dimensions(embedder.dimensions());
    }
    let memory = Arc::new(MemoryLayer::with_config(config).await?);

    // Purge expired memories, and checkpoint and truncate the WAL, in the background
    if maintenance.cleanup_interval > 0 {
        info!(
            "Expiry cleanup every {} seconds",
            maintenance.cleanup_interval
        );
        spawn_cleanup(
            Arc::clone(&memory),
            Duration::from_secs(maintenance.cleanup_interval),
        );
    } else {
        info!("Expiry cleanup disabled");
    }
    if maintenance.wal_checkpoint_interval > 0 {
        info!(
            "WAL checkpoint every {} seconds, keeping {} hour(s) of segments",
            maintenance.wal_checkpoint_interval, maintenance.wal_retention_hours
        );
        spawn_wal_checkpoints(
            Arc::clone(&memory),
            Duration::from_secs(maintenance.wal_checkpoint_interval),
            Duration::from_secs(maintenance.wal_retention_hours * 3600),
        );
    } else {
        info!("WAL checkpoints disabled");
    }

    // Create app state
    let state = Arc::new(match embedder {
        Some(embedder) => {
            info!(
                "Embedding new memories with {} ({} dimensions)",
                embedder.model_id(),
                embedder.dimensions()
            );
            AppState::with_embedder(Arc::clone(&memory), Arc::new(embedder))
        }
        None => {
            info!("No embedding model configured: vector search is off");
            AppState::new(Arc::clone(&memory))
        }
    });

    // Make sure an administrator can sign in to the admin UI and the management routes
    let env_token = std::env::var("AIDB_ADMIN_TOKEN").ok();
    match bootstrap_admin(&state, env_token.as_deref())? {
        AdminBootstrap::FromEnv => info!("Admin token set from AIDB_ADMIN_TOKEN"),
        AdminBootstrap::Existing => {}
        AdminBootstrap::Created { token } => {
            // Printed once: only the token's hash is stored
            println!();
            println!("No admin agent existed, so one was created. Its token is shown only now:");
            println!();
            println!("    {}", token);
            println!();
            println!("Enter it in the admin UI under Settings, or send it as");
            println!("`Authorization: Bearer <token>`. Set AIDB_ADMIN_TOKEN to choose your own.");
            println!();
        }
    }
    if options.cors_origins.is_empty() {
        info!("CORS: same-origin only (set AIDB_CORS_ORIGINS or --cors-origin to allow others)");
    } else {
        info!("CORS: allowing origins {:?}", options.cors_origins);
    }

    // Delete audit entries past their retention, now and then every hour
    if maintenance.audit_retention_days > 0 {
        info!(
            "Audit log: keeping {} day(s) of entries",
            maintenance.audit_retention_days
        );
        spawn_audit_retention(Arc::clone(&state), maintenance.audit_retention_days);
    } else {
        info!("Audit log: keeping every entry");
    }

    // Create router with optional UI serving
    let app = create_router_with_options(state, options);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    // With port 0 the system picks the port, so report the one it picked
    let addr = listener.local_addr()?;
    match &tls_acceptor {
        Some(_) => info!("Listening on https://{}", addr),
        None => {
            info!("Listening on http://{}", addr);
            info!("TLS not configured - running in plain HTTP mode");
            if !addr.ip().is_loopback() {
                warn!(
                    "{} is reachable from other machines without TLS: bearer tokens cross \
                     the network in clear text. Use --tls-cert and --tls-key, or a TLS proxy",
                    addr
                );
            }
        }
    }
    serve(listener, app, tls_acceptor).await;

    // Flush what the WAL and the store hold before the process exits
    if let Err(e) = memory.sync() {
        error!("Failed to sync the store on shutdown: {}", e);
    }
    info!("Server stopped");
    Ok(())
}

/// Resolve when the process is asked to stop: Ctrl-C (SIGINT) or SIGTERM
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            error!("Failed to listen for Ctrl-C: {}", e);
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(e) => {
                error!("Failed to listen for SIGTERM: {}", e);
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("Shutdown signal received: finishing requests in flight");
}

/// Serve HTTP, or HTTPS with `tls`, until a shutdown signal; then stop accepting and give the
/// requests in flight up to [`SHUTDOWN_DRAIN_TIMEOUT`] to finish
///
/// Each connection gets [`HEADER_READ_TIMEOUT`] to send request headers (so idle or trickling
/// clients cannot hold connections open) and, with TLS, [`TLS_HANDSHAKE_TIMEOUT`] to finish
/// the handshake. A failed accept (such as running out of file descriptors) is logged and
/// retried, not fatal.
async fn serve(listener: tokio::net::TcpListener, app: axum::Router, tls: Option<TlsAcceptor>) {
    let graceful = GracefulShutdown::new();
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        let (stream, peer_addr) = tokio::select! {
            _ = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok(connection) => connection,
                Err(e) => {
                    warn!("Failed to accept a connection: {}", e);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };

        let app = app.clone();
        let tls = tls.clone();
        let watcher = graceful.watcher();
        tokio::spawn(async move {
            let service = TowerToHyperService::new(app);
            let mut builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
            builder
                .http1()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_READ_TIMEOUT);
            builder.http2().timer(TokioTimer::new());

            let result = match tls {
                Some(acceptor) => {
                    let tls_stream =
                        match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream))
                            .await
                        {
                            Ok(Ok(tls_stream)) => tls_stream,
                            Ok(Err(e)) => {
                                warn!("TLS handshake failed from {}: {}", peer_addr, e);
                                return;
                            }
                            Err(_) => {
                                warn!("TLS handshake from {} timed out", peer_addr);
                                return;
                            }
                        };
                    let connection = builder.serve_connection(TokioIo::new(tls_stream), service);
                    watcher.watch(connection.into_owned()).await
                }
                None => {
                    let connection = builder.serve_connection(TokioIo::new(stream), service);
                    watcher.watch(connection.into_owned()).await
                }
            };
            if let Err(e) = result {
                warn!("Error serving connection from {}: {}", peer_addr, e);
            }
        });
    }

    // Stop accepting new connections, and let the open ones finish (bounded)
    drop(listener);
    tokio::select! {
        _ = graceful.shutdown() => info!("All connections closed"),
        _ = tokio::time::sleep(SHUTDOWN_DRAIN_TIMEOUT) => {
            warn!("Shutdown: connections still open after {:?}, closing them", SHUTDOWN_DRAIN_TIMEOUT)
        }
    }
}

/// Delete audit entries older than `days` days, now and then every
/// [`AUDIT_RETENTION_INTERVAL`], in a background task
fn spawn_audit_retention(state: Arc<AppState>, days: u64) -> tokio::task::JoinHandle<()> {
    // Bounded so the date arithmetic cannot overflow; a century is "keep everything" anyway
    let days = days.min(36_500) as i64;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(AUDIT_RETENTION_INTERVAL);
        loop {
            interval.tick().await;
            let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
            let audit_store = Arc::clone(&state.audit_store);
            match tokio::task::spawn_blocking(move || audit_store.cleanup_before(&cutoff)).await {
                Ok(Ok(0)) => {}
                Ok(Ok(removed)) => info!(
                    "Audit log: removed {} entries older than {} day(s)",
                    removed, days
                ),
                Ok(Err(e)) => error!("Audit log cleanup failed: {}", e),
                Err(e) => error!("Audit log cleanup task failed: {}", e),
            }
        }
    })
}

async fn init_database(data_dir: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    info!("Initializing database at {:?}", data_dir);

    // Create directories
    std::fs::create_dir_all(data_dir)?;

    // Initialize memory layer (creates all necessary directories and files)
    let _memory = MemoryLayer::with_data_dir(data_dir).await?;

    info!("Database initialized successfully");
    Ok(())
}

fn show_status(data_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !data_dir.exists() {
        println!("Database not initialized. Run 'aidb init' first.");
        return Ok(());
    }
    let stats = collect_stats(data_dir)?;

    println!("AIDB Status");
    println!("============");
    println!("Data directory: {}", data_dir.display());
    println!(
        "Memories: {} live, {} deleted",
        stats.memories, stats.deleted
    );
    println!(
        "Scopes: {}, agents: {}, policies: {}",
        stats.scopes, stats.agents, stats.policies
    );
    println!("Run `aidb stats` for details.");
    Ok(())
}

fn show_stats(data_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let stats = collect_stats(data_dir)?;
    let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);

    println!("AIDB Statistics");
    println!("===============");
    println!("Data directory: {}", data_dir.display());
    println!();
    println!("Memories");
    println!("  Live:     {}", stats.memories);
    println!(
        "  Deleted:  {} (purged after their retention)",
        stats.deleted
    );
    println!("  Expired:  {} (purged by the next cleanup)", stats.expired);
    if !stats.by_modality.is_empty() {
        println!("  By modality:");
        for (modality, count) in &stats.by_modality {
            println!("    {:<12} {}", modality, count);
        }
    }
    if !stats.by_scope.is_empty() {
        let mut scopes: Vec<_> = stats.by_scope.iter().collect();
        scopes.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        println!("  By scope (top 20 of {}):", scopes.len());
        for (scope, count) in scopes.into_iter().take(20) {
            println!("    {:<38} {}", scope, count);
        }
    }
    println!();
    println!("Access control");
    println!("  Scopes:   {}", stats.scopes);
    println!("  Agents:   {}", stats.agents);
    println!("  Policies: {}", stats.policies);
    println!("  Audit log entries: {}", stats.audit_entries);
    println!();
    println!("Storage");
    println!("  RocksDB:  {:.2} MiB", mib(stats.kv_bytes));
    println!(
        "  WAL:      {} segment(s), {:.2} MiB",
        stats.wal_segments,
        mib(stats.wal_bytes)
    );
    match stats.last_checkpoint {
        Some(sequence) => println!("  Last WAL checkpoint: sequence {}", sequence),
        None => println!("  Last WAL checkpoint: none"),
    }
    Ok(())
}

fn run_export(
    data_dir: &Path,
    output: Option<&Path>,
    scopes: &[String],
    include_deleted: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let scopes = scopes
        .iter()
        .map(|scope| {
            aidb_memory::ScopeStore::scope_id_for(scope)
                .ok_or_else(|| format!("Invalid scope {:?}: use \"global\" or a scope id", scope))
        })
        .collect::<Result<Vec<_>, _>>()?;
    match output {
        Some(path) => {
            let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
            let written = export_memories(data_dir, &mut file, &scopes, include_deleted)?;
            eprintln!("Exported {} memories to {}", written, path.display());
        }
        None => {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            export_memories(data_dir, &mut lock, &scopes, include_deleted)?;
        }
    }
    Ok(())
}

async fn run_import(
    data_dir: &Path,
    file: &Path,
    replace: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let input =
        std::fs::File::open(file).map_err(|e| format!("Cannot open {}: {}", file.display(), e))?;
    std::fs::create_dir_all(data_dir)?;
    let memory = MemoryLayer::with_data_dir(data_dir)
        .await
        .map_err(|e| open_error(data_dir, e))?;
    let report = import_memories(&memory, &mut std::io::BufReader::new(input), replace).await?;

    println!("Imported: {}", report.imported);
    if replace {
        println!("Replaced: {}", report.replaced);
    }
    if report.skipped_existing > 0 {
        println!(
            "Skipped (id already stored; --replace overwrites): {}",
            report.skipped_existing
        );
    }
    if !report.skipped_unknown_scope.is_empty() {
        println!("Skipped (scope not in this store; create the scope first):");
        for (scope, count) in &report.skipped_unknown_scope {
            println!("  {}: {}", scope, count);
        }
    }
    Ok(())
}

async fn run_query(data_dir: &PathBuf, query: &str) -> Result<(), Box<dyn std::error::Error>> {
    use aidb_core::CapabilityToken;
    use aidb_query::QueryExecutor;

    if !data_dir.exists() {
        println!("Database not initialized. Run 'aidb init' first.");
        return Ok(());
    }

    let memory = Arc::new(MemoryLayer::with_data_dir(data_dir).await?);
    let executor = QueryExecutor::new(memory);

    let token = CapabilityToken::root();
    let results = executor.execute(query, &token).await?;

    println!("Query results ({} rows):", results.len());
    println!("---");

    for mem in results {
        println!("ID: {}", mem.id);
        if let Some(text) = mem.as_text() {
            let preview = if text.len() > 100 {
                format!("{}...", &text[..100])
            } else {
                text.to_string()
            };
            println!("Content: {}", preview);
        }
        println!("Modality: {:?}", mem.modality);
        println!("---");
    }

    Ok(())
}

fn create_backup(data_dir: &PathBuf, output: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    info!("Creating backup of {:?} to {:?}", data_dir, output);

    if !data_dir.exists() {
        println!("Database not initialized. Run 'aidb init' first.");
        return Ok(());
    }

    let manager = BackupManager::new(data_dir);
    let metadata = manager.create_backup(output)?;

    println!("Backup created successfully!");
    println!("========================");
    println!("Output file: {:?}", output);
    println!("Files backed up: {}", metadata.file_count);
    println!("Total size: {} bytes", metadata.total_size);
    println!("WAL sequence: {}", metadata.wal_sequence);
    println!("Created at: {}", metadata.created_at);

    Ok(())
}

fn restore_backup(
    data_dir: &PathBuf,
    input: &PathBuf,
    force: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    info!("Restoring backup from {:?} to {:?}", input, data_dir);
    if force {
        println!(
            "Replacing the contents of {:?} (--force); they are moved aside, not deleted",
            data_dir
        );
    }

    // Refuses a non-empty directory without --force; with it, moves the old contents aside
    let manager = BackupManager::new(data_dir);
    let report = manager.restore_backup_report(input, force)?;
    let metadata = report.metadata;

    println!("Backup restored successfully!");
    println!("============================");
    println!("Files restored: {}", metadata.file_count);
    println!("Original backup date: {}", metadata.created_at);
    println!("Data directory: {:?}", data_dir);
    if let Some(previous) = report.previous_data_dir {
        println!("Previous contents moved to: {:?}", previous);
    }

    Ok(())
}

fn verify_backup(input: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    info!("Verifying backup file: {:?}", input);

    // Create a temporary manager (data_dir doesn't matter for verify)
    let manager = BackupManager::new("/tmp");
    let metadata = manager.verify_backup(input)?;

    println!("Backup verification: PASSED");
    println!("===========================");
    println!("Backup file: {:?}", input);
    println!("Version: {}", metadata.version);
    println!("Files: {}", metadata.file_count);
    println!("Total size: {} bytes", metadata.total_size);
    println!("WAL sequence: {}", metadata.wal_sequence);
    println!("Created at: {}", metadata.created_at);
    println!("Original source: {}", metadata.source_dir);

    Ok(())
}

async fn restore_pitr(
    data_dir: &PathBuf,
    backup: &PathBuf,
    wal_source: &PathBuf,
    timestamp: &str,
    force: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    info!(
        "Point-in-Time Recovery: restoring to timestamp {}",
        timestamp
    );

    // Parse timestamp - support both RFC 3339 and Unix milliseconds
    let target_ts = parse_timestamp(timestamp)?;

    if force {
        println!(
            "Replacing the contents of {:?} (--force); they are moved aside, not deleted",
            data_dir
        );
    }
    let manager = BackupManager::new(data_dir);
    let result = manager.restore_pitr(backup, wal_source, target_ts, force)?;

    // Opening the store applies the replayed WAL entries to it
    let memory = MemoryLayer::with_data_dir(data_dir)
        .await
        .map_err(|e| open_error(data_dir, e))?;
    let live = memory.store().stats().total;

    println!("Point-in-Time Recovery completed!");
    println!("=================================");
    println!(
        "Base backup restored: {} files",
        result.backup_metadata.file_count
    );
    println!("WAL entries replayed: {}", result.entries_replayed);
    println!("Memories now stored: {}", live);
    println!("Target timestamp: {} ms", result.target_timestamp);
    println!("Target time: {}", format_timestamp(result.target_timestamp));
    println!("Data directory: {:?}", data_dir);
    if let Some(ref previous) = result.previous_data_dir {
        println!("Previous contents moved to: {:?}", previous);
    }

    Ok(())
}

/// Default hours of sealed WAL segments kept for point-in-time recovery
const DEFAULT_WAL_RETENTION_HOURS: u64 = 24;

/// Default seconds between WAL checkpoints in the server
const DEFAULT_WAL_CHECKPOINT_INTERVAL_SECS: u64 = 3600;

async fn wal_checkpoint(
    data_dir: &Path,
    retention_hours: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    if !data_dir.exists() {
        println!("Database not initialized. Run 'aidb init' first.");
        return Ok(());
    }
    let memory = MemoryLayer::with_data_dir(data_dir)
        .await
        .map_err(|e| open_error(data_dir, e))?;
    let result = memory
        .store()
        .checkpoint_wal(Duration::from_secs(retention_hours * 3600))?;
    match result.sequence {
        Some(sequence) => println!("WAL checkpoint written at sequence {}", sequence),
        None => println!("Nothing written since the last checkpoint"),
    }
    println!(
        "Removed {} WAL segment(s) older than {} hour(s)",
        result.removed_segments, retention_hours
    );
    Ok(())
}

/// Explain a failure to open a store: usually another process holds its RocksDB lock
fn open_error(dir: &Path, err: impl std::fmt::Display) -> Box<dyn std::error::Error> {
    format!(
        "Could not open the store at {}: {}. If the server or aidb-mcp is using it, stop it \
         first: RocksDB lets only one process open a store.",
        dir.display(),
        err
    )
    .into()
}

async fn run_repair(
    data_dir: &Path,
    mcp_dir: Option<&Path>,
    apply: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let verb = |planned: &'static str, done: &'static str| if apply { done } else { planned };
    println!(
        "AIDB repair ({})",
        if apply {
            "applying changes"
        } else {
            "dry run: nothing is changed; run again with --apply"
        }
    );
    println!();

    // The REST server's store
    println!("Server store: {}", data_dir.display());
    let mut pending = false;
    if !data_dir.exists() {
        println!("  Not found, skipped");
    } else {
        let memory = MemoryLayer::with_data_dir(data_dir)
            .await
            .map_err(|e| open_error(data_dir, e))?;
        let state = AppState::new(Arc::new(memory));
        let report = aidb_api::repair::repair_store(&state, apply).await?;
        state.memory.sync()?;
        if report.is_clean() {
            println!("  Nothing to repair");
        }
        if !report.agents_without_scope.is_empty() {
            println!(
                "  Agents without a private scope: {} ({} an agent scope under global)",
                report.agents_without_scope.len(),
                verb("would create", "created")
            );
            for agent in &report.agents_without_scope {
                println!(
                    "    {} ({}): scope {}",
                    agent.agent_name, agent.agent_id, agent.scope_id
                );
            }
        }
        if !report.agents_with_stale_ids.is_empty() {
            println!(
                "  Agents whose team/org ids are not their scopes: {} ({} from the scope chain)",
                report.agents_with_stale_ids.len(),
                verb("would recompute", "recomputed")
            );
        }
        if !report.unknown_scopes.is_empty() {
            let total: usize = report.unknown_scopes.iter().map(|s| s.memories).sum();
            println!(
                "  Memories in scopes the scope store does not know: {} in {} scope(s) \
                 ({} each as an org scope under global)",
                total,
                report.unknown_scopes.len(),
                verb("would register", "registered")
            );
            for scope in &report.unknown_scopes {
                println!(
                    "    {}: {} memories -> {}",
                    scope.scope_id, scope.memories, scope.recovered_name
                );
            }
        }
        pending |= !report.is_clean();
    }
    println!();

    // The MCP server's store
    if let Some(mcp_dir) = mcp_dir {
        println!("MCP store: {}", mcp_dir.display());
        if !mcp_dir.exists() {
            println!("  Not found, skipped");
        } else {
            let report = aidb_mcp::repair_mcp_store(mcp_dir, apply)
                .await
                .map_err(|e| open_error(mcp_dir, e))?;
            match report.default_scope {
                Some(scope) => println!("  Default scope: {}", scope),
                None => println!("  Default scope: none yet (--apply creates one)"),
            }
            if report.stale_entities() == 0 {
                println!("  Nothing to repair ({} entities)", report.entities);
            } else {
                println!(
                    "  Entities in old per-session scopes: {} of {} ({} into the default scope)",
                    report.stale_entities(),
                    report.entities,
                    verb("would move", "moved")
                );
                for (scope, count) in &report.stale_scopes {
                    println!("    {}: {} entities", scope, count);
                }
                pending = true;
            }
        }
        println!();
    }

    if pending && !apply {
        println!("Run `aidb repair --apply` to make these changes.");
    }
    Ok(())
}

fn show_wal_info(
    data_dir: &PathBuf,
    wal_dir: Option<&std::path::Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let wal_path = wal_dir
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| data_dir.join("wal"));

    info!("Showing WAL information for: {:?}", wal_path);

    if !wal_path.exists() {
        println!("WAL directory does not exist: {:?}", wal_path);
        println!("Initialize the database or specify a valid WAL directory.");
        return Ok(());
    }

    let manager = BackupManager::new(data_dir);
    let info = manager.get_wal_stats(&wal_path)?;

    println!("WAL Information");
    println!("===============");
    println!("WAL directory: {:?}", wal_path);
    println!("Total entries: {}", info.entry_count);

    if let (Some(min_ts), Some(max_ts)) = (info.min_timestamp, info.max_timestamp) {
        println!("Time range:");
        println!("  Earliest: {} ({})", format_timestamp(min_ts), min_ts);
        println!("  Latest:   {} ({})", format_timestamp(max_ts), max_ts);
    }

    if let (Some(min_seq), Some(max_seq)) = (info.min_sequence, info.max_sequence) {
        println!("Sequence range: {} - {}", min_seq, max_seq);
    }

    println!();
    println!("Use these timestamps with 'restore-pitr --timestamp <value>'");

    Ok(())
}

/// Parse a timestamp string - supports RFC 3339 or Unix milliseconds
fn parse_timestamp(s: &str) -> Result<u64, Box<dyn std::error::Error>> {
    // Try Unix milliseconds first
    if let Ok(ms) = s.parse::<u64>() {
        return Ok(ms);
    }

    // Try RFC 3339 format
    use chrono::{DateTime, Utc};
    let dt: DateTime<Utc> = s.parse()?;
    Ok(dt.timestamp_millis() as u64)
}

/// Format a Unix milliseconds timestamp as RFC 3339
fn format_timestamp(ts: u64) -> String {
    use chrono::{TimeZone, Utc};
    let dt = Utc.timestamp_millis_opt(ts as i64);
    match dt {
        chrono::LocalResult::Single(dt) => dt.to_rfc3339(),
        _ => format!("{} ms (invalid)", ts),
    }
}
