//! The HTTP seam. Backends talk to [`Http`], so tests can answer by URL.

use std::fmt;
use std::io::Read;
use std::time::Duration;

pub struct Response {
    pub status: u16,
    pub etag: Option<String>,
    pub body: Box<dyn Read + Send>,
}

impl Response {
    pub fn text(mut self) -> Result<String, Error> {
        let mut bytes = Vec::new();
        self.body.read_to_end(&mut bytes).map_err(|_| Error::Network)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Fails on anything but 2xx, like Dio's default.
    pub fn ok(self) -> Result<Self, Error> {
        if (200..300).contains(&self.status) { Ok(self) } else { Err(Error::Status(self.status)) }
    }
}

pub trait Http: Sync {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, Error>;
}

impl<T: Http + ?Sized> Http for &T {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, Error> {
        (**self).get(url, headers)
    }
}

/// Messages are fixed, because request URLs hold Xtream credentials and
/// nothing from them may reach the UI or logs.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    Status(u16),
    Timeout,
    Network,
    Format,
    Playlist(String),
    Other,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Status(s) => write!(f, "Server returned HTTP {s}"),
            Self::Timeout => f.write_str("The server timed out"),
            Self::Network => f.write_str("Could not reach the server"),
            Self::Format => f.write_str("The server sent an invalid response"),
            Self::Playlist(m) => f.write_str(m),
            Self::Other => f.write_str("Something went wrong"),
        }
    }
}

impl std::error::Error for Error {}

/// The real client: 15s to connect and 2 minutes for a response, as in Dart.
pub struct Ureq(ureq::Agent);

impl Default for Ureq {
    fn default() -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(120)))
            .build();
        Self(config.into())
    }
}

impl Http for Ureq {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, Error> {
        let mut request = self.0.get(url);
        for (k, v) in headers {
            request = request.header(*k, *v);
        }
        let response = request.call().map_err(|e| match e {
            ureq::Error::Timeout(_) => Error::Timeout,
            _ => Error::Network,
        })?;
        let etag = response.headers().get("etag").and_then(|v| v.to_str().ok()).map(String::from);
        Ok(Response {
            status: response.status().as_u16(),
            etag,
            body: Box::new(response.into_body().into_reader()),
        })
    }
}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Other
    }
}
