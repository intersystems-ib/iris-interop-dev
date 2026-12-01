//! One CSP cookie store per identity, and the logout that ends their sessions (#438).
//!
//! Every authenticated request without a session cookie opens a CSP session on `/api/atelier`, and
//! the session lasts until the web application's timeout (3600 s by default). With a licence that
//! counts users, each open session is a connection on the user's unit: up to
//! `$SYSTEM.License.MaxConnections()` (25) share it, and from the 26th the user pays a unit per
//! connection. The interop and admin handlers each built a client with a jar of its own, so every
//! call opened a session, and nothing ever ended one.
//!
//! Now every client of a connection takes the store of its identity ([`store_for`]: the server's
//! base URL and the user), so a process holds one session per web application and account. Two
//! accounts never share a store: IRIS reads `CSPSESSIONID` before the `Authorization` header, so a
//! shared jar would run the second account's call in the first account's session. [`shared_store`]
//! is the store of the clients built without a connection ([`IrisConnection::http_client`]).
//!
//! Each store records the path of every `CSPSESSIONID*` cookie IRIS sets, and [`logout_blocking`]
//! sends `?IRISLogout=end` to each when the process ends. IRIS ends the session the cookie names
//! and answers 401 with no body, so the reply is not checked. Ported from upstream iris-agentic-dev
//! e068a8d (its #132), keyed per identity as upstream later did (its 171 S7).
//!
//! [`IrisConnection::http_client`]: crate::iris::connection::IrisConnection::http_client

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use reqwest::cookie::{CookieStore, Jar};
use reqwest::header::HeaderValue;
use reqwest::Url;

const SESSION_COOKIE_PREFIX: &str = "CSPSESSIONID";

/// A `reqwest` cookie jar that also records where each CSP session lives.
#[derive(Default)]
pub struct CspSessionStore {
    jar: Jar,
    /// `origin + cookie path` of each session, e.g. `http://localhost:52773/api/atelier/`.
    sessions: Mutex<BTreeSet<String>>,
}

impl CspSessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// One `?IRISLogout=end` URL per CSP session this store has seen and not yet ended.
    pub fn logout_urls(&self) -> Vec<String> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|base| format!("{base}?IRISLogout=end"))
            .collect()
    }

    /// Stop tracking the sessions whose path `url` falls under: they were ended by a logout sent
    /// elsewhere, and a second logout with their stale cookie would only open and end a new one.
    pub fn forget(&self, url: &str) {
        let Some(target) = origin_and_path(url) else {
            return;
        };
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|base| !target.starts_with(base.as_str()));
    }

    fn record(&self, header: &HeaderValue, url: &Url) {
        let Ok(text) = header.to_str() else { return };
        let mut parts = text.split(';').map(str::trim);
        // `split` always yields one item, so a header with no name reads as an empty name.
        let name = parts
            .next()
            .unwrap_or_default()
            .split('=')
            .next()
            .unwrap_or_default();
        if !name.starts_with(SESSION_COOKIE_PREFIX) {
            return;
        }
        let path = parts
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| k.eq_ignore_ascii_case("path"))
            .map(|(_, v)| v.to_string())
            // RFC 6265 5.1.4: with no Path attribute the cookie belongs to the request's directory.
            .unwrap_or_else(|| {
                let p = url.path();
                p[..=p.rfind('/').unwrap_or(0)].to_string()
            });
        let path = if path.ends_with('/') {
            path
        } else {
            format!("{path}/")
        };
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(format!("{}{path}", url.origin().ascii_serialization()));
    }
}

impl CookieStore for CspSessionStore {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let headers: Vec<&HeaderValue> = cookie_headers.collect();
        for header in &headers {
            self.record(header, url);
        }
        self.jar.set_cookies(&mut headers.into_iter(), url);
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        self.jar.cookies(url)
    }
}

fn origin_and_path(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    Some(format!("{}{}", u.origin().ascii_serialization(), u.path()))
}

static SHARED: LazyLock<Arc<CspSessionStore>> = LazyLock::new(|| Arc::new(CspSessionStore::new()));

static IDENTITIES: LazyLock<Mutex<BTreeMap<String, Arc<CspSessionStore>>>> =
    LazyLock::new(Default::default);

/// The store of the clients built without a connection.
pub fn shared_store() -> Arc<CspSessionStore> {
    SHARED.clone()
}

/// The registry key of `username` on the server at `base_url`: scheme, host, port and prefix as
/// the connection holds them, and the user without regard to case (IRIS user names are not
/// case-sensitive).
pub fn identity_key(base_url: &str, username: &str) -> String {
    format!(
        "{}|{}",
        base_url.trim_end_matches('/').to_ascii_lowercase(),
        username.to_ascii_lowercase()
    )
}

/// The store every client of `username` on the server at `base_url` shares, created on first use
/// and registered for [`logout_blocking`].
pub fn store_for(base_url: &str, username: &str) -> Arc<CspSessionStore> {
    IDENTITIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(identity_key(base_url, username))
        .or_default()
        .clone()
}

/// Every store that has seen a session, with its logout URLs.
fn stores_with_sessions() -> Vec<(Arc<CspSessionStore>, Vec<String>)> {
    let identities: Vec<Arc<CspSessionStore>> = IDENTITIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    std::iter::once(SHARED.clone())
        .chain(identities)
        .map(|s| {
            let urls = s.logout_urls();
            (s, urls)
        })
        .filter(|(_, urls)| !urls.is_empty())
        .collect()
}

/// [`CspSessionStore::forget`] on every store.
pub fn forget_everywhere(url: &str) {
    SHARED.forget(url);
    for store in IDENTITIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
    {
        store.forget(url);
    }
}

/// End every CSP session any store has seen. Waits at most `timeout` in all; a session it cannot
/// end still times out on its own.
///
/// Runs on a thread of its own with its own runtime, so it can be called after `main`'s runtime
/// has returned and from inside a tokio task alike.
pub fn logout_blocking(timeout: Duration) {
    let stores = stores_with_sessions();
    if stores.is_empty() {
        return;
    }
    let insecure = crate::iris::connection::tls_checks_off();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        rt.block_on(async {
            let mut sends = tokio::task::JoinSet::new();
            for (store, urls) in stores {
                // A session ends only when the logout carries its cookie, so each store logs out
                // through a client that holds it.
                let Ok(client) = reqwest::Client::builder()
                    .danger_accept_invalid_certs(insecure)
                    .cookie_provider(store.clone())
                    .build()
                else {
                    continue;
                };
                for url in urls {
                    let client = client.clone();
                    let store = store.clone();
                    sends.spawn(async move {
                        match client.get(&url).timeout(timeout).send().await {
                            Ok(_) => store.forget(&url),
                            Err(e) => tracing::debug!("CSP logout {url} failed: {e}"),
                        }
                    });
                }
            }
            while sends.join_next().await.is_some() {}
        });
        let _ = done_tx.send(());
    });
    let _ = done_rx.recv_timeout(timeout);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_cookie(store: &CspSessionStore, header: &str, url: &str) {
        let h = HeaderValue::from_str(header).unwrap();
        store.set_cookies(&mut std::iter::once(&h), &Url::parse(url).unwrap());
    }

    #[test]
    fn a_session_cookie_is_recorded_under_its_path() {
        let s = CspSessionStore::new();
        set_cookie(
            &s,
            "CSPSESSIONID-SP-52773-UP-api-atelier-=abc; path=/api/atelier/; httpOnly;",
            "http://localhost:52773/api/atelier/v1/USER/action/query",
        );
        assert_eq!(
            s.logout_urls(),
            vec!["http://localhost:52773/api/atelier/?IRISLogout=end"]
        );
    }

    #[test]
    fn other_cookies_are_kept_but_not_recorded() {
        let s = CspSessionStore::new();
        let url = "http://localhost:52773/api/atelier/v1/USER/doc/A.cls";
        set_cookie(&s, "CSPWSERVERID=xyz; path=/;", url);
        assert!(s.logout_urls().is_empty());
        assert!(
            s.cookies(&Url::parse(url).unwrap()).is_some(),
            "the jar still sends the cookie"
        );
    }

    #[test]
    fn a_cookie_without_a_path_belongs_to_the_request_directory() {
        let s = CspSessionStore::new();
        set_cookie(
            &s,
            "CSPSESSIONID=abc",
            "http://h:1/api/atelier/v1/USER/doc/A.cls",
        );
        assert_eq!(
            s.logout_urls(),
            vec!["http://h:1/api/atelier/v1/USER/doc/?IRISLogout=end"]
        );
    }

    #[test]
    fn forget_drops_the_sessions_a_url_falls_under() {
        let s = CspSessionStore::new();
        set_cookie(
            &s,
            "CSPSESSIONID=a; path=/api/atelier/",
            "http://h:1/api/atelier/",
        );
        set_cookie(&s, "CSPSESSIONID=b; path=/api/oms/", "http://h:1/api/oms/x");
        s.forget("http://h:1/api/atelier/?IRISLogout=end");
        assert_eq!(s.logout_urls(), vec!["http://h:1/api/oms/?IRISLogout=end"]);
    }

    #[test]
    fn one_store_per_identity() {
        let a = store_for("http://Host:1/", "_SYSTEM");
        let b = store_for("http://host:1", "_system");
        let c = store_for("http://host:1", "other");
        assert!(Arc::ptr_eq(&a, &b), "same server and user, case aside");
        assert!(!Arc::ptr_eq(&a, &c), "two accounts never share a jar");
    }
}
