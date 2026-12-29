//! OAuth 2.0 authorization code flow for Box desktop apps with a loopback listener on
//! `http://localhost:<port>`, token exchange, single-use refresh token rotation, and revocation.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openexplorer_i18n::{t, tr};
use serde::Deserialize;

use crate::api::{Fail, net_text};
use crate::{ClientConfig, Result};

const AUTHORIZE: &str = "https://account.box.com/api/oauth2/authorize";
const WAIT: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub expires_in: u64,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub token_type: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("access_token", &"<redacted>")
            .field("expires_in", &self.expires_in)
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "<redacted>"))
            .field("token_type", &self.token_type)
            .finish()
    }
}

/// An in-progress browser sign-in: open [`PendingLogin::url`], then call
/// [`PendingLogin::finish_until`] on a background thread.
pub struct PendingLogin {
    listeners: Vec<TcpListener>,
    redirect: String,
    state: String,
    pub url: String,
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| tr!("common.no_random_generator_from_the", error = e))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Opens the loopback listener on `cfg.port` and builds Box's authorization URL.
pub fn begin(cfg: &ClientConfig) -> Result<PendingLogin> {
    let v4 = TcpListener::bind(("127.0.0.1", cfg.port)).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse {
            tr!("box.login_port_in_use", port = cfg.port)
        } else {
            tr!("common.couldnt_open_the_logins_local", error = e)
        }
    })?;
    let mut listeners = vec![v4];
    if let Ok(v6) = TcpListener::bind(("::1", cfg.port)) {
        listeners.push(v6);
    }
    let redirect = cfg.redirect();
    let state = random_token()?;
    let url = url::Url::parse_with_params(
        AUTHORIZE,
        &[
            ("response_type", "code"),
            ("client_id", cfg.client_id.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("state", state.as_str()),
        ],
    )
    .map_err(|e| e.to_string())?
    .to_string();
    Ok(PendingLogin { listeners, redirect, state, url })
}

impl PendingLogin {
    /// Waits for the browser redirect (up to five minutes) and exchanges its code for tokens.
    pub fn finish(self, cfg: &ClientConfig, api_host: &str) -> Result<Tokens> {
        self.finish_until(cfg, api_host, &|| false)
    }

    /// [`PendingLogin::finish`], stopping early once `stop()` returns `true`.
    pub fn finish_until(self, cfg: &ClientConfig, api_host: &str, stop: &dyn Fn() -> bool) -> Result<Tokens> {
        let code = self.wait_for_code(stop)?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        let resp = agent
            .post(&format!("{api_host}/oauth2/token"))
            .send_form([
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("client_id", cfg.client_id.as_str()),
                ("client_secret", cfg.client_secret.as_str()),
                ("redirect_uri", self.redirect.as_str()),
            ])
            .map_err(|e| net_text(&e))?;
        let tokens = token_answer(resp).map_err(String::from)?;
        if tokens.refresh_token.as_deref().is_none_or(str::is_empty) {
            return Err(t!("box.no_refresh_token").into());
        }
        Ok(tokens)
    }

    pub(crate) fn wait_for_code(&self, stop: &dyn Fn() -> bool) -> Result<String> {
        for l in &self.listeners {
            l.set_nonblocking(true).map_err(|e| e.to_string())?;
        }
        let deadline = Instant::now() + WAIT;
        loop {
            let mut idle = true;
            for l in &self.listeners {
                match l.accept() {
                    Ok((stream, _)) => {
                        idle = false;
                        if let Some(answer) = self.answer(stream)? {
                            return answer;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(tr!("common.error_on_the_logins_local", error = e)),
                }
            }
            if idle {
                if stop() {
                    return Err(t!("box.login_replaced").into());
                }
                if Instant::now() > deadline {
                    return Err(t!("common.the_login_expired_the_browser").into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    fn answer(&self, mut stream: TcpStream) -> Result<Option<Result<String>>> {
        stream.set_nonblocking(false).map_err(|e| e.to_string())?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).is_err() {
            return Ok(None);
        }
        let target = line.split_whitespace().nth(1).unwrap_or("");
        if !target.starts_with('/') {
            return Ok(None);
        }
        let Ok(url) = url::Url::parse(&format!("http://localhost{target}")) else { return Ok(None) };
        let q = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
        let (code, error, state) = (q("code"), q("error"), q("state"));
        if code.is_none() && error.is_none() {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return Ok(None);
        }
        let result = if state.as_deref() != Some(self.state.as_str()) {
            Err(t!("common.the_login_came_back_with").to_string())
        } else if let Some(e) = error {
            Err(if e == "access_denied" {
                t!("common.login_cancelled_in_the_browser").to_string()
            } else {
                tr!("box.login_refused_reason", reason = q("error_description").unwrap_or(e))
            })
        } else {
            Ok(code.unwrap_or_default())
        };
        let (title, body) = match &result {
            Ok(_) => (t!("common.connected"), t!("common.done_you_can_close_this")),
            Err(_) => (t!("common.login_not_finished"), t!("common.the_login_wasnt_finished_go")),
        };
        let html = format!(
            "<!doctype html><meta charset=utf-8><title>Open Explorer</title>\
             <body style=\"font-family:system-ui;display:grid;place-items:center;height:90vh\">\
             <div><h2>{title}</h2><p>{body}</p></div>"
        );
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        );
        Ok(Some(result))
    }
}

fn token_answer(mut resp: ureq::http::Response<ureq::Body>) -> std::result::Result<Tokens, Fail> {
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().map_err(|e| Fail::Other(net_text(&e)))?;
    if !(200..300).contains(&status) {
        let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let error = v.get("error").and_then(|e| e.as_str()).unwrap_or("");
        let said = v.get("error_description").and_then(|e| e.as_str()).unwrap_or(error);
        if matches!(error, "invalid_grant" | "unauthorized_client") {
            return Err(Fail::Auth(t!("box.access_revoked").into()));
        }
        return Err(Fail::Other(tr!("box.login_refused_http", status, said)));
    }
    serde_json::from_str(&body).map_err(|e| Fail::Other(tr!("box.unexpected_answer", error = e)))
}

/// Exchanges a single-use refresh token for a new `(access_token, refresh_token)` pair.
pub fn refresh(agent: &ureq::Agent, api_host: &str, client_id: &str, client_secret: &str, refresh_token: &str) -> std::result::Result<Tokens, Fail> {
    let resp = agent
        .post(&format!("{api_host}/oauth2/token"))
        .send_form([
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
            ("client_secret", client_secret),
        ])
        .map_err(|e| Fail::Other(net_text(&e)))?;
    token_answer(resp)
}

/// Best-effort revocation of an access or refresh token on disconnect.
pub fn revoke(agent: &ureq::Agent, api_host: &str, client_id: &str, client_secret: &str, token: &str) {
    let _ = agent
        .post(&format!("{api_host}/oauth2/revoke"))
        .send_form([("client_id", client_id), ("client_secret", client_secret), ("token", token)]);
}

#[cfg(test)]
impl PendingLogin {
    pub(crate) fn state_for_test(&self) -> &str {
        &self.state
    }

    pub(crate) fn port_for_test(&self) -> u16 {
        self.listeners[0].local_addr().unwrap().port()
    }
}
