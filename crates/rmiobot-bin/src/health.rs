use anyhow::{Context, Result};
use rmiobot_config::HealthConfig;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

pub struct HealthServer {
    ready: Arc<AtomicBool>,
    last_polling_error_epoch_sec: Arc<AtomicU64>,
    address: SocketAddr,
    task: JoinHandle<()>,
}

impl HealthServer {
    pub async fn start(config: &HealthConfig) -> Result<Option<Self>> {
        if !config.enabled {
            return Ok(None);
        }
        let address = format!("{}:{}", config.host, config.port);
        let listener = TcpListener::bind(&address)
            .await
            .with_context(|| format!("健康检查端口绑定失败: {address}"))?;
        let address = listener.local_addr()?;
        let ready = Arc::new(AtomicBool::new(false));
        let shared_ready = Arc::clone(&ready);
        let last_polling_error_epoch_sec = Arc::new(AtomicU64::new(0));
        let shared_polling_error = Arc::clone(&last_polling_error_epoch_sec);
        let task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let ready = Arc::clone(&shared_ready);
                        let last_polling_error = Arc::clone(&shared_polling_error);
                        tokio::spawn(async move {
                            let application_ready = ready.load(Ordering::Acquire);
                            let polling_healthy =
                                polling_is_healthy(last_polling_error.load(Ordering::Acquire));
                            if let Err(error) =
                                respond(stream, application_ready && polling_healthy).await
                            {
                                debug!(?error, "health request failed");
                            }
                        });
                    }
                    Err(error) => warn!(?error, "health accept failed"),
                }
            }
        });
        Ok(Some(Self {
            ready,
            last_polling_error_epoch_sec,
            address,
            task,
        }))
    }

    pub fn mark_ready(&self) {
        self.ready.store(true, Ordering::Release);
    }

    pub fn reporter(&self) -> HealthReporter {
        HealthReporter {
            last_polling_error_epoch_sec: Arc::clone(&self.last_polling_error_epoch_sec),
        }
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

#[derive(Clone)]
pub struct HealthReporter {
    last_polling_error_epoch_sec: Arc<AtomicU64>,
}

impl HealthReporter {
    pub fn mark_polling_error(&self) {
        self.last_polling_error_epoch_sec
            .store(now_epoch_sec(), Ordering::Release);
    }
}

const POLLING_RECOVERY_GRACE: Duration = Duration::from_secs(90);

fn now_epoch_sec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn polling_is_healthy(last_error_epoch_sec: u64) -> bool {
    last_error_epoch_sec == 0
        || now_epoch_sec().saturating_sub(last_error_epoch_sec) > POLLING_RECOVERY_GRACE.as_secs()
}

impl Drop for HealthServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn respond(mut stream: TcpStream, ready: bool) -> Result<()> {
    let mut request = [0_u8; 1024];
    let size = stream.read(&mut request).await?;
    let first_line = String::from_utf8_lossy(&request[..size])
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    let (status, body) = if first_line.starts_with("GET /live ") {
        ("200 OK", r#"{"status":"alive"}"#)
    } else if first_line.starts_with("GET /health ") && ready {
        ("200 OK", r#"{"status":"ok","ready":true}"#)
    } else if first_line.starts_with("GET /health ") {
        (
            "503 Service Unavailable",
            r#"{"status":"starting","ready":false}"#,
        )
    } else {
        ("404 Not Found", r#"{"status":"not_found"}"#)
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    async fn get(address: SocketAddr, path: &str) -> String {
        let mut stream = TcpStream::connect(address).await.expect("connect");
        stream
            .write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
            .await
            .expect("write");
        let mut response = String::new();
        stream.read_to_string(&mut response).await.expect("read");
        response
    }

    #[tokio::test]
    async fn readiness_changes_from_503_to_200() {
        let config = HealthConfig {
            enabled: true,
            host: "127.0.0.1".into(),
            port: 0,
        };
        let server = HealthServer::start(&config)
            .await
            .expect("start")
            .expect("enabled");
        assert!(get(server.address(), "/health")
            .await
            .starts_with("HTTP/1.1 503"));
        assert!(get(server.address(), "/live")
            .await
            .starts_with("HTTP/1.1 200"));
        server.mark_ready();
        assert!(get(server.address(), "/health")
            .await
            .starts_with("HTTP/1.1 200"));
        server.reporter().mark_polling_error();
        assert!(get(server.address(), "/health")
            .await
            .starts_with("HTTP/1.1 503"));
    }
}
