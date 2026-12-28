use clap::Parser;
use jarvis::auth::{self, DeviceRole};
use jarvis::clock::SystemClock;
use jarvis::config::{resolve_db_path, AdminAction, Cli, Command, Config};
use jarvis::server;
use jarvis::store::Store;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("jarvis=info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let clock = Arc::new(SystemClock);

    match cli.command {
        Command::Serve(serve_args) => {
            let config = Config::from_serve_args(*serve_args);
            let running = server::spawn_servers(config, clock).await?;
            tracing::info!(
                control_addr = %running.control_addr,
                display_addr = %running.display_addr,
                profile = running.state.config.profile.as_str(),
                "jarvis service listening"
            );

            tokio::signal::ctrl_c().await?;
            tracing::info!("shutting down jarvis service");
            running.shutdown().await;
        }
        Command::Admin(admin_args) => match admin_args.action {
            AdminAction::PairCode {
                device_name,
                ttl_seconds,
                data_dir,
                db_path,
                json,
            } => {
                let db = resolve_db_path(&data_dir, db_path.as_ref());
                let store = Store::open(db, clock).await?;
                let issued = auth::issue_pairing_code(
                    &store,
                    &device_name,
                    DeviceRole::Controller,
                    ttl_seconds,
                )
                .await?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&issued)?);
                } else {
                    println!("{}", issued.code);
                }
            }
            AdminAction::DisplayCode {
                device_name,
                ttl_seconds,
                data_dir,
                db_path,
                json,
            } => {
                let db = resolve_db_path(&data_dir, db_path.as_ref());
                let store = Store::open(db, clock).await?;
                let issued = auth::issue_pairing_code(
                    &store,
                    &device_name,
                    DeviceRole::Display,
                    ttl_seconds,
                )
                .await?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&issued)?);
                } else {
                    println!("{}", issued.code);
                }
            }
            AdminAction::ListDevices {
                data_dir,
                db_path,
                json,
            } => {
                let db = resolve_db_path(&data_dir, db_path.as_ref());
                let store = Store::open(db, clock).await?;
                let devices = auth::list_devices(&store).await?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&devices)?);
                } else if devices.is_empty() {
                    println!("No devices paired.");
                } else {
                    for d in devices {
                        let status = match d.revoked_at {
                            Some(ts) => format!("revoked ({})", ts.to_rfc3339()),
                            None => "active".to_string(),
                        };
                        println!(
                            "{}\t{}\t{}\tcreated={}\t{}",
                            d.id,
                            d.role.as_str(),
                            d.name,
                            d.created_at.to_rfc3339(),
                            status
                        );
                    }
                }
            }
            AdminAction::RevokeDevice {
                id,
                data_dir,
                db_path,
            } => {
                let db = resolve_db_path(&data_dir, db_path.as_ref());
                let store = Store::open(db, clock).await?;
                let revoked = auth::revoke_device(&store, &id).await?;
                if revoked {
                    println!("Revoked device {id}.");
                } else {
                    eprintln!("Device {id} was not found or already revoked.");
                    std::process::exit(1);
                }
            }
            AdminAction::Backup {
                dest,
                data_dir,
                db_path,
            } => {
                let db = resolve_db_path(&data_dir, db_path.as_ref());
                let store = Store::open(db, clock).await?;
                store.backup_to_path(&dest).await?;
                println!("Backed up database to {}", dest.display());
            }
            AdminAction::Restore {
                src,
                data_dir,
                db_path,
                invalidate_sessions: _,
            } => {
                let db = resolve_db_path(&data_dir, db_path.as_ref());
                let _restored = Store::restore_from_path(&src, &db, clock).await?;
                println!(
                    "Restored database from {} to {} and invalidated all sessions and pairing codes.",
                    src.display(),
                    db.display()
                );
            }
            AdminAction::InvalidateSessions { data_dir, db_path } => {
                let db = resolve_db_path(&data_dir, db_path.as_ref());
                let store = Store::open(db, clock).await?;
                let (devices, codes) = store.invalidate_all_sessions().await?;
                println!(
                    "Invalidated {devices} device session(s) and {codes} unused pairing code(s)."
                );
            }
        },
    }

    Ok(())
}
