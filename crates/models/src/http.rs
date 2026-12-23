//! HTTP agent with the same TLS setup as emberwick-net: SChannel and the Windows
//! certificate store, no clang-built crypto.

use std::time::Duration;

use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// `per_read` bounds the silence between two reads of a body, so a stalled
/// download fails instead of hanging; `None` keeps reads unbounded.
pub fn agent(per_read: Option<Duration>) -> Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .max_redirects(5)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(per_read)
        .user_agent(emberwick_core::app::user_agent())
        .build()
        .into()
}

/// Description of a transport error in the UI language.
pub fn describe(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(_) => emberwick_core::tr!("Zeitüberschreitung", "Timed out").into(),
        ureq::Error::HostNotFound => emberwick_core::tr!(
            "Server nicht gefunden (keine Internetverbindung?)",
            "Server not found (no internet connection?)"
        )
        .into(),
        ureq::Error::ConnectionFailed => {
            emberwick_core::tr!("Verbindung fehlgeschlagen", "Connection failed").into()
        }
        ureq::Error::Io(io) => {
            emberwick_core::tr!("Verbindungsfehler: {io}", "Connection error: {io}", io = io)
        }
        other => other.to_string(),
    }
}
