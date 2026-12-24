//! Client side of the root service.
use crate::protocol::{BUS_NAME, ERROR_FAILED, INTERFACE, PATH, Request, Status};
use std::{fmt, time::Duration};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;
use zbus::{Connection, fdo::DBusProxy};

#[derive(Debug)]
pub struct Error {
    pub message: String,
    /// Another gateway may still work.
    pub retryable: bool,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Error {}
impl From<zbus::Error> for Error {
    fn from(error: zbus::Error) -> Self {
        let (message, retryable) = match &error {
            zbus::Error::MethodError(name, message, _) => match name.as_str() {
                "org.freedesktop.DBus.Error.ServiceUnknown" => (
                    "The GP Connect system service is not installed.".into(),
                    false,
                ),
                name => (
                    message.clone().unwrap_or_else(|| name.into()),
                    name == ERROR_FAILED,
                ),
            },
            error => (
                format!("Could not reach the GP Connect system service. {error}"),
                false,
            ),
        };
        Self { message, retryable }
    }
}

async fn call(connection: &Connection, method: &str) -> Result<zbus::Message, zbus::Error> {
    connection
        .call_method(Some(BUS_NAME), PATH, Some(INTERFACE), method, &())
        .await
}

/// Returns once the tunnel is up. Closing this connection early makes the service stop.
pub async fn connect(request: &Request, cancel: &CancellationToken) -> Result<(), Error> {
    let connection = Connection::system().await?;
    let body = (serde_json::to_string(request).expect("requests are serializable"),);
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        result = connection.call_method(Some(BUS_NAME), PATH, Some(INTERFACE), "Connect", &body) => Some(result),
    };
    let _ = connection.close().await;
    match result {
        Some(result) => Ok(result.map(drop)?),
        None => Err(Error {
            message: "Cancelled.".into(),
            retryable: false,
        }),
    }
}

pub async fn disconnect() -> Result<(), Error> {
    let connection = Connection::system().await?;
    Ok(call(&connection, "Disconnect").await.map(drop)?)
}

/// Reads the tunnel state without starting an idle service.
async fn read(connection: &Connection) -> Result<Status, zbus::Error> {
    let bus = DBusProxy::new(connection).await?;
    if !bus.name_has_owner(BUS_NAME.try_into()?).await? {
        return Ok(Status::default());
    }
    let reply = call(connection, "Status").await?;
    let body: String = reply.body().deserialize()?;
    serde_json::from_str(&body).map_err(|e| zbus::Error::Failure(e.to_string()))
}

pub async fn status() -> Status {
    match Connection::system().await {
        Ok(connection) => read(&connection).await.unwrap_or_default(),
        Err(_) => Status::default(),
    }
}

/// Reports the tunnel state every second until the receiver is gone.
pub async fn watch(reports: UnboundedSender<Status>) {
    loop {
        if let Ok(connection) = Connection::system().await {
            loop {
                match read(&connection).await {
                    Ok(status) => {
                        if reports.send(status).is_err() {
                            return;
                        }
                    }
                    // The service can exit between the two calls. Ask again.
                    Err(zbus::Error::MethodError(..)) => {}
                    Err(_) => break,
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
