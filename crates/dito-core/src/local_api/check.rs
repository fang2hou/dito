//! The connection check of the Local API page: one real request to the running service, the way a client would make it.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckFailure {
    /// Nothing answered on the port.
    Unreachable,
    /// The service refused the token.
    Unauthorized,
    Other(u16),
}

pub async fn check_connection(port: u16, token: &str) -> Result<(), CheckFailure> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| CheckFailure::Unreachable)?;
    let sent = client.get(format!("http://127.0.0.1:{port}/v1/models")).bearer_auth(token).send().await;
    match sent.map_err(|_| CheckFailure::Unreachable)?.status().as_u16() {
        200..=299 => Ok(()),
        401 => Err(CheckFailure::Unauthorized),
        other => Err(CheckFailure::Other(other)),
    }
}
