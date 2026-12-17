//! The node's Docker, which workerd starts Durable Objects' containers on.
//! workerd pulls no image it is given as a class's default
//! (`ContainerOptions.imageName`), so a node pulls each before its
//! generation starts.

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// `image` with a tag: Docker pulls every tag of a reference without one.
pub fn tagged(image: &str) -> String {
    let last = image.rsplit('/').next().unwrap_or(image);
    if image.contains('@') || last.contains(':') { image.to_string() } else { format!("{image}:latest") }
}

/// One request to the Docker API over its unix socket; the status and body.
async fn request(socket: &str, method: &str, path: &str) -> Result<(u16, String)> {
    let mut s = UnixStream::connect(socket).await.with_context(|| format!("connecting to Docker at {socket}"))?;
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: docker\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
        .await?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await?;
    let text = String::from_utf8_lossy(&raw);
    let status = text.split(' ').nth(1).and_then(|c| c.parse().ok()).context("no HTTP status from Docker")?;
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
    Ok((status, body))
}

fn encode(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Pulls `image` unless Docker has it.
pub async fn ensure_image(socket: &str, image: &str) -> Result<()> {
    let image = tagged(image);
    let (status, _) = request(socket, "GET", &format!("/images/{}/json", encode(&image))).await?;
    if status == 200 {
        return Ok(());
    }
    tracing::info!(%image, "pulling container image");
    let (status, body) = request(socket, "POST", &format!("/images/create?fromImage={}", encode(&image))).await?;
    // The pull streams JSON progress lines; a failure is one with "error".
    let failed = body.lines().find(|l| l.contains("\"error\""));
    if status != 200 || failed.is_some() {
        bail!("pulling {image}: {status} {}", failed.unwrap_or(body.trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn tags() {
        assert_eq!(super::tagged("nginx"), "nginx:latest");
        assert_eq!(super::tagged("registry.example.com:5000/app"), "registry.example.com:5000/app:latest");
        assert_eq!(super::tagged("ghcr.io/a/b:1.2"), "ghcr.io/a/b:1.2");
        assert_eq!(super::tagged("a/b@sha256:00"), "a/b@sha256:00");
    }
}
