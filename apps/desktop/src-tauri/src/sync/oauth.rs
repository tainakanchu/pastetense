//! Google sign-in for installed apps: system browser + loopback redirect +
//! PKCE (S256) + `state`. The only scope is `drive.appdata` (a hidden,
//! app-private folder in the user's Drive; no access to their files).
//!
//! The OAuth client is baked in at build time from `PASTETENSE_GOOGLE_CLIENT_ID`
//! / `PASTETENSE_GOOGLE_CLIENT_SECRET` (a desktop client's secret is not
//! confidential, but it is kept out of the repository anyway).

use std::future::Future;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use zeroize::Zeroizing;

use super::http::{Http, Method, Request};

pub const SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
/// How long the loopback listener waits for the browser.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const HEAD_LIMIT: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Client {
    pub id: &'static str,
    pub secret: &'static str,
}

/// The OAuth client built into this binary, if any.
pub fn client() -> Option<Client> {
    let id = option_env!("PASTETENSE_GOOGLE_CLIENT_ID")?.trim();
    if id.is_empty() {
        return None;
    }
    Some(Client {
        id,
        secret: option_env!("PASTETENSE_GOOGLE_CLIENT_SECRET")
            .unwrap_or("")
            .trim(),
    })
}

fn random_token(bytes: usize) -> Result<String, String> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    Ok(B64URL.encode(b))
}

/// RFC 7636 S256 challenge for `verifier`.
pub fn challenge_for(verifier: &str) -> String {
    B64URL.encode(Sha256::digest(verifier.as_bytes()))
}

// ---------------------------------------------------------------- loopback

/// What the browser sent to the loopback listener.
#[derive(Debug, PartialEq, Eq)]
pub enum Callback {
    Code {
        code: String,
        state: String,
    },
    Error {
        error: String,
        state: String,
    },
    /// Anything else (favicon, stray request): answered with 404, keep waiting.
    Other,
}

/// Parse the request head (`GET /?code=..&state=.. HTTP/1.1 ...`).
pub fn parse_request(head: &str) -> Callback {
    let line = head.lines().next().unwrap_or("");
    let mut parts = line.split(' ');
    let (Some("GET"), Some(target)) = (parts.next(), parts.next()) else {
        return Callback::Other;
    };
    let Some(query) = target.strip_prefix("/?") else {
        return Callback::Other;
    };
    let (mut code, mut state, mut error) = (None, None, None);
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match &*k {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            _ => {}
        }
    }
    match (code, error, state) {
        (Some(code), None, Some(state)) => Callback::Code { code, state },
        (_, Some(error), Some(state)) => Callback::Error { error, state },
        _ => Callback::Other,
    }
}

fn page(status: &str, title: &str, body: &str) -> Vec<u8> {
    let html = format!(
        "<!doctype html><html lang=\"ja\"><meta charset=\"utf-8\"><title>pastetense</title>\
         <style>body{{font:15px/1.6 system-ui,sans-serif;display:grid;place-items:center;\
         height:90vh;margin:0;color:#222}}@media(prefers-color-scheme:dark){{body{{background:#1c1c1e;color:#eee}}}}\
         main{{text-align:center}}h1{{font-size:18px;font-weight:600}}</style>\
         <main><h1>{title}</h1><p>{body}</p></main></html>"
    );
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{html}",
        html.len()
    )
    .into_bytes()
}

async fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while buf.len() < HEAD_LIMIT {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8(buf).ok()
}

/// One browser sign-in: listener bound, URL ready to open.
pub struct LoginFlow {
    listener: TcpListener,
    pub redirect_uri: String,
    pub auth_url: String,
    state: String,
    pub verifier: Zeroizing<String>,
}

impl LoginFlow {
    pub async fn start(client: Client) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| format!("ログイン待ち受けを開始できません: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}/");
        let state = random_token(16)?;
        let verifier = Zeroizing::new(random_token(32)?);
        let mut url = url::Url::parse(AUTH_URL).map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("client_id", client.id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", SCOPE)
            .append_pair("code_challenge", &challenge_for(&verifier))
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("access_type", "offline")
            // Always return a refresh token, also when signing in again.
            .append_pair("prompt", "consent");
        Ok(Self {
            listener,
            redirect_uri,
            auth_url: url.into(),
            state,
            verifier,
        })
    }

    /// Wait for the redirect (until `cancel` resolves or `LOGIN_TIMEOUT`).
    /// Returns the authorization code once `state` matched.
    pub async fn wait(&self, cancel: impl Future<Output = ()>) -> Result<String, String> {
        tokio::select! {
            r = self.accept_code() => r,
            _ = cancel => Err("ログインを中止しました".into()),
            _ = tokio::time::sleep(LOGIN_TIMEOUT) => Err("ログインがタイムアウトしました".into()),
        }
    }

    async fn accept_code(&self) -> Result<String, String> {
        loop {
            let Ok((mut stream, _)) = self.listener.accept().await else {
                continue;
            };
            let head = tokio::time::timeout(Duration::from_secs(5), read_head(&mut stream))
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            let (reply, result) = match parse_request(&head) {
                Callback::Code { code, state } if state == self.state => (
                    page(
                        "200 OK",
                        "ログインしました",
                        "pastetense に戻ってください。このタブは閉じて大丈夫です。",
                    ),
                    Some(Ok(code)),
                ),
                Callback::Error { error, state } if state == self.state => (
                    page(
                        "200 OK",
                        "ログインできませんでした",
                        "pastetense に戻ってやり直してください。このタブは閉じて大丈夫です。",
                    ),
                    Some(Err(if error == "access_denied" {
                        "ログインがキャンセルされました".to_string()
                    } else {
                        format!("ログインできませんでした: {error}")
                    })),
                ),
                // Wrong / missing state: not our redirect. Keep waiting.
                Callback::Code { .. } | Callback::Error { .. } => (
                    page(
                        "400 Bad Request",
                        "無効なリクエスト",
                        "state が一致しません。",
                    ),
                    None,
                ),
                Callback::Other => (page("404 Not Found", "Not Found", ""), None),
            };
            let _ = stream.write_all(&reply).await;
            let _ = stream.shutdown().await;
            if let Some(r) = result {
                return r;
            }
        }
    }
}

// ---------------------------------------------------------------- tokens

#[derive(Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub expires_in: u64,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse")
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum TokenError {
    /// The refresh token was revoked / expired: the user must sign in again.
    Invalid,
    Other(String),
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: String,
}

async fn token_request<H: Http>(
    http: &H,
    form: &[(&str, &str)],
) -> Result<TokenResponse, TokenError> {
    let res = http
        .send(Request::new(Method::Post, TOKEN_URL).form(form))
        .await
        .map_err(TokenError::Other)?;
    if res.ok() {
        return serde_json::from_slice(&res.body).map_err(|e| TokenError::Other(e.to_string()));
    }
    let err = serde_json::from_slice::<ErrorBody>(&res.body)
        .map(|b| b.error)
        .unwrap_or_default();
    if err == "invalid_grant" {
        Err(TokenError::Invalid)
    } else {
        Err(TokenError::Other(format!(
            "Google: {} {}",
            res.status,
            if err.is_empty() { res.text() } else { err }
        )))
    }
}

/// Authorization code → tokens. Checks that Drive access was actually granted
/// (the consent screen lets the user untick it).
pub async fn exchange<H: Http>(
    http: &H,
    client: Client,
    flow: &LoginFlow,
    code: &str,
) -> Result<TokenResponse, String> {
    let t = token_request(
        http,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client.id),
            ("client_secret", client.secret),
            ("redirect_uri", &flow.redirect_uri),
            ("code_verifier", &flow.verifier),
        ],
    )
    .await
    .map_err(|e| match e {
        TokenError::Invalid => "ログインに失敗しました（コードが無効です）".to_string(),
        TokenError::Other(e) => e,
    })?;
    if let Some(scope) = &t.scope {
        if !scope.split(' ').any(|s| s == SCOPE) {
            return Err("Google Drive へのアクセスが許可されませんでした".into());
        }
    }
    if t.refresh_token.is_none() {
        return Err("Google から更新トークンを受け取れませんでした".into());
    }
    Ok(t)
}

pub async fn refresh<H: Http>(
    http: &H,
    client: Client,
    refresh_token: &str,
) -> Result<TokenResponse, TokenError> {
    token_request(
        http,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client.id),
            ("client_secret", client.secret),
        ],
    )
    .await
}

/// Best effort: revoking the refresh token also invalidates its access tokens.
pub async fn revoke<H: Http>(http: &H, token: &str) -> Result<(), String> {
    let res = http
        .send(Request::new(Method::Post, REVOKE_URL).form(&[("token", token)]))
        .await?;
    // 400 = already invalid: fine for a logout.
    if res.ok() || res.status == 400 {
        Ok(())
    } else {
        Err(format!("Google: {}", res.status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_challenge() {
        // base64url(sha256(verifier)) without padding; cross-checked with Python's hashlib.
        assert_eq!(
            challenge_for("dBjftJeZ4CVP-mB92K27uhbUJU1p1r7wW1gFWFOEjXk"),
            "bwWFMyPfdG9qreDhH2lmftFx_dFeLDalzcT1gb_j68g"
        );
        let v = random_token(32).unwrap();
        assert_eq!(v.len(), 43);
        assert!(v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert_ne!(v, random_token(32).unwrap());
    }

    #[test]
    fn loopback_request_parser() {
        assert_eq!(
            parse_request("GET /?state=s%2B1&code=4%2F0Ab_x&scope=a+b HTTP/1.1\r\nHost: x\r\n\r\n"),
            Callback::Code {
                code: "4/0Ab_x".into(),
                state: "s+1".into()
            }
        );
        assert_eq!(
            parse_request("GET /?error=access_denied&state=s HTTP/1.1\r\n\r\n"),
            Callback::Error {
                error: "access_denied".into(),
                state: "s".into()
            }
        );
        assert_eq!(
            parse_request("GET /favicon.ico HTTP/1.1\r\n\r\n"),
            Callback::Other
        );
        assert_eq!(
            parse_request("POST /?code=x&state=s HTTP/1.1\r\n\r\n"),
            Callback::Other
        );
        assert_eq!(parse_request("GET /?code=x HTTP/1.1"), Callback::Other);
        assert_eq!(parse_request(""), Callback::Other);
    }

    async fn get(port: u16, path: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    #[test]
    fn login_flow_checks_state_and_returns_code() {
        let client = Client {
            id: "cid.apps.googleusercontent.com",
            secret: "sec",
        };
        tauri::async_runtime::block_on(async {
            let flow = LoginFlow::start(client).await.unwrap();
            let url = url::Url::parse(&flow.auth_url).unwrap();
            let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(q["scope"], SCOPE);
            assert_eq!(q["code_challenge_method"], "S256");
            assert_eq!(q["code_challenge"], challenge_for(&flow.verifier));
            assert_eq!(q["redirect_uri"], flow.redirect_uri);
            let state = q["state"].clone();
            let port = url::Url::parse(&flow.redirect_uri).unwrap().port().unwrap();

            let browser = async {
                assert!(get(port, "/favicon.ico").await.starts_with("HTTP/1.1 404"));
                let forged = get(port, "/?code=evil&state=nope").await;
                assert!(forged.starts_with("HTTP/1.1 400"));
                let ok = get(port, &format!("/?code=good&state={state}")).await;
                assert!(ok.contains("閉じて大丈夫です"), "{ok}");
            };
            let (code, ()) = tokio::join!(flow.wait(std::future::pending()), browser);
            assert_eq!(code.unwrap(), "good");

            // Cancellation.
            let flow = LoginFlow::start(client).await.unwrap();
            let err = flow.wait(async {}).await.unwrap_err();
            assert!(err.contains("中止"));
        });
    }
}
