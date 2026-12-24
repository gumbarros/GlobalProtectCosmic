//! Sign-in through the default browser. The portal finishes by opening a
//! `globalprotectcallback:` link, which starts this app again to deliver the result.
use anyhow::{Context, bail};
use gpapi::{auth::SamlAuthData, credential::Credential};
use std::path::Path;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::Command,
};

pub const SCHEME: &str = "globalprotectcallback:";
const MIME_TYPE: &str = "x-scheme-handler/globalprotectcallback";
const HANDLER: &str = "io.github.gumbarros.GlobalProtectCosmic.Callback.desktop";
/// The upstream package delivers callbacks to the same socket.
const UPSTREAM_HANDLER: &str = "gpgui.desktop";

pub fn gpauth_installed() -> bool {
    Path::new("/usr/bin/gpauth").is_file() || Path::new("/usr/local/bin/gpauth").is_file()
}

pub async fn sign_in(request: &str) -> anyhow::Result<Credential> {
    register_handler().await?;
    let receiver = auth::AuthCallbackReceiver::bind()?;
    let data: SamlAuthData = if request.starts_with("http://") || request.starts_with("https://") {
        open(request).await?;
        receiver.receive().await?
    } else {
        // The portal sent a form instead of a link. Serve it to the browser once.
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let path = format!("/{}", uuid::Uuid::new_v4());
        open(&format!("http://{}{path}", listener.local_addr()?)).await?;
        tokio::select! {
            data = receiver.receive() => data?,
            error = serve(&listener, &path, request) => return Err(error),
        }
    };
    Ok(data.into())
}

async fn register_handler() -> anyhow::Result<()> {
    let current = xdg_mime(&["query", "default", MIME_TYPE]).await?;
    if current == HANDLER || (current == UPSTREAM_HANDLER && gpauth_installed()) {
        return Ok(());
    }
    xdg_mime(&["default", HANDLER, MIME_TYPE]).await?;
    if xdg_mime(&["query", "default", MIME_TYPE]).await? != HANDLER {
        bail!("Could not register GP Connect to receive the browser sign-in.");
    }
    Ok(())
}

async fn xdg_mime(args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("xdg-mime")
        .args(args)
        .output()
        .await
        .context("Install xdg-utils to sign in with a browser.")?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().into())
}

async fn open(url: &str) -> anyhow::Result<()> {
    let status = Command::new("xdg-open")
        .arg(url)
        .status()
        .await
        .context("Install xdg-utils to sign in with a browser.")?;
    if !status.success() {
        bail!("Could not open the browser.");
    }
    Ok(())
}

/// Keeps serving the form, so a page reload works. Returns only on failure.
async fn serve(listener: &TcpListener, path: &str, form: &str) -> anyhow::Error {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                // Browsers may open spare connections, so never wait on one for long.
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    respond(stream, path, form),
                )
                .await;
            }
            Err(error) => return error.into(),
        }
    }
}

async fn respond(stream: TcpStream, path: &str, form: &str) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream.take(16 * 1024));
    let mut request = String::new();
    stream.read_line(&mut request).await?;
    let mut line = String::new();
    while stream.read_line(&mut line).await? > 2 {
        line.clear();
    }
    let mut words = request.split(' ');
    let allowed = words.next() == Some("GET") && words.next() == Some(path);
    let (status, body) = if allowed {
        ("200 OK", form)
    } else {
        ("404 Not Found", "")
    };
    let mut stream = stream.into_inner().into_inner();
    stream
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    stream.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn form_needs_the_secret_path() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let get = async |path: &str| {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream
                .write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.unwrap();
            reply
        };
        tokio::select! {
            error = serve(&listener, "/secret", "<form>") => panic!("{error}"),
            _ = async {
                assert!(!get("/").await.contains("<form>"));
                for _ in 0..2 {
                    assert!(get("/secret").await.ends_with("\r\n\r\n<form>"));
                }
            } => {}
        }
    }
}
