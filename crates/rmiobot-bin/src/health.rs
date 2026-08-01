use anyhow::{Context, Result};
use rmiobot_config::HealthConfig;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

pub struct HealthServer {
    ready: Arc<AtomicBool>,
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
        let task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let ready = Arc::clone(&shared_ready);
                        tokio::spawn(async move {
                            if let Err(error) = respond(stream, ready.load(Ordering::Relaxed)).await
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
            address,
            task,
        }))
    }

    pub fn mark_ready(&self) {
        self.ready.store(true, Ordering::Release);
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }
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
    }
}
