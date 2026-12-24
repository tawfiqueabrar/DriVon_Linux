//! One GET, over the system's own certificates and proxy.

use std::time::Duration;

/// The answer's status. None: no answer.
pub fn status(url: &str, headers: &[(&str, String)]) -> Option<u32> {
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .user_agent("DriVon")
        .tls_config(tls)
        .build()
        .into();
    let mut r = agent.get(url);
    for (k, v) in headers {
        r = r.header(*k, v);
    }
    r.call().ok().map(|a| u32::from(a.status().as_u16()))
}
