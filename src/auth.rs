use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use reqwest::{Client, Url};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const RESOURCE: &str = "https://api.openai.com/v1";
const DYNAMIC: &str = "dynamic_agent_client";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const PLAN: &str = "chatgpt.tokens.use.direct";

#[derive(Serialize, Deserialize)]
struct Account {
    client_id: String,
    subject: String,
    access: String,
    refresh: String,
    expires: u64,
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn random() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("no secure randomness"))?;
    Ok(bytes)
}
fn locked(dir: &Path) -> Result<File> {
    let f = File::options()
        .create(true)
        .truncate(false)
        .mode(0o600)
        .write(true)
        .open(dir.join("auth.lock"))?;
    f.try_lock()
        .context("another login or token refresh in progress")?;
    Ok(f)
}
fn save(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(dir)?;
    f.write_all(data)?;
    f.as_file().sync_all()?;
    f.persist(dir.join(name))?;
    Ok(())
}
fn host(dir: &Path) -> Result<String> {
    let path = dir.join("host_id");
    if path.try_exists()? {
        return Ok(fs::read_to_string(path)?);
    }
    let mut b = random()?;
    b[6] = (b[6] & 15) | 64;
    b[8] = (b[8] & 63) | 128;
    let hex: String = b[..16].iter().map(|n| format!("{n:02x}")).collect();
    let id = format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    save(dir, "host_id", id.as_bytes())?;
    Ok(id)
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing {k}"))
}
impl Account {
    fn update(&mut self, dir: &Path, v: &Value, login: bool) -> Result<()> {
        if login || v.get("scope").is_some() {
            ensure!(
                field(v, "scope")?.split_whitespace().any(|s| s == PLAN),
                "ChatGPT plan usage permission required"
            );
        }
        self.access = field(v, "access_token")?.into();
        if login || v.get("refresh_token").is_some() {
            self.refresh = field(v, "refresh_token")?.into();
        }
        self.expires = now()?
            .checked_add(v["expires_in"].as_u64().context("missing expiry")?)
            .context("invalid expiry")?;
        save(dir, "auth.json", &serde_json::to_vec(self)?)
    }
}
pub async fn access(client: &Client) -> Result<String> {
    access_in(client, &crate::saved::root()?).await
}
async fn access_in(client: &Client, dir: &Path) -> Result<String> {
    // Account writes use atomic rename. Only refresh needs exclusive access.
    let read = || -> Result<Account> {
        Ok(serde_json::from_slice(
            &fs::read(dir.join("auth.json")).context("run turncache login")?,
        )?)
    };
    let current = read()?;
    if current.expires > now()? + 300 {
        return Ok(current.access);
    }
    let _lock = locked(dir)?;
    let mut a = read()?;
    if a.expires <= now()? + 300 {
        let v: Value = client
            .post(TOKEN)
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", &a.client_id),
                ("refresh_token", &a.refresh),
                ("resource", RESOURCE),
            ])
            .send()
            .await?
            .error_for_status()
            .context("refresh failed, run turncache login")?
            .json()
            .await?;
        a.update(dir, &v, false)?;
    }
    Ok(a.access)
}

fn callback(url: &Url, state: &str, id: &str) -> Result<(String, String)> {
    let mut params = std::collections::HashMap::new();
    for (k, v) in url.query_pairs() {
        ensure!(
            params.insert(k, v).is_none(),
            "duplicate callback parameter"
        );
    }
    ensure!(
        url.path() == "/auth/callback" && params.get("state").is_some_and(|s| s == state),
        "invalid OAuth callback"
    );
    ensure!(!params.contains_key("error"), "authorization denied");
    let issued = params.get("client_id").map(|s| s.as_ref()).unwrap_or(id);
    ensure!(
        !issued.is_empty() && issued != DYNAMIC && (id == DYNAMIC || issued == id),
        "invalid registration"
    );
    Ok((
        issued.into(),
        params
            .get("code")
            .filter(|c| !c.is_empty())
            .context("missing code")?
            .to_string(),
    ))
}
fn wait(
    listener: TcpListener,
    state: &str,
    id: &str,
    ui: &mut crate::ui::Ui,
) -> Result<(String, String)> {
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(300) {
        let (mut socket, _) = match listener.accept() {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                ui.wait_for_login()?;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        socket.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut line = String::new();
        if BufReader::new((&socket).take(16384))
            .read_line(&mut line)
            .is_err()
        {
            continue;
        }
        let Some(path) = line
            .strip_prefix("GET ")
            .and_then(|s| s.split_once(' '))
            .map(|p| p.0)
        else {
            continue;
        };
        if !path.starts_with("/auth/callback?") {
            continue;
        }
        let Ok(url) = Url::parse(&format!("http://127.0.0.1{path}")) else {
            continue;
        };
        if !url.query_pairs().any(|(k, v)| k == "state" && v == state) {
            let _ = socket
                .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\nInvalid state");
            continue;
        }
        let result = callback(&url, state, id);
        socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Type: text/plain\r\n\r\nReturn to Turncache to check sign-in.")?;
        return result;
    }
    bail!("login timed out")
}
pub async fn login(client: &Client, ui: &mut crate::ui::Ui, browser: bool) -> Result<()> {
    let dir = crate::saved::root()?;
    let _lock = locked(&dir)?;
    let path = dir.join("auth.json");
    let prev: Option<Account> = if path.try_exists()? {
        Some(serde_json::from_slice(&fs::read(path)?)?)
    } else {
        None
    };
    let id = prev.as_ref().map_or(DYNAMIC, |a| &a.client_id);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let redirect = format!("http://{}/auth/callback", listener.local_addr()?);
    let state = B64.encode(random()?);
    let nonce = B64.encode(random()?);
    let verifier = B64.encode(random()?);
    let challenge = B64.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
    let mut url = Url::parse("https://auth.openai.com/api/accounts/authorize")?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", id),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        (
            "scope",
            "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
        ),
        ("resource", RESOURCE),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("ext_agent_host_id", &host(&dir)?),
    ]);
    if id == DYNAMIC {
        url.query_pairs_mut()
            .append_pair("agent_name_hint", "Turncache");
    }
    if !ui.is_terminal() {
        eprintln!("Continue with ChatGPT in your browser:\n{url}");
    }
    if browser {
        let launcher = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let status = std::process::Command::new(launcher)
            .arg(url.as_str())
            .status()
            .context("could not launch browser, use turncache login --no-browser")?;
        ensure!(
            status.success(),
            "browser launcher failed, use turncache login --no-browser"
        );
    }
    let (issued, code) = wait(listener, &state, id, ui)?;
    let v: Value = client
        .post(TOKEN)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", &issued),
            ("code", &code),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect),
            ("resource", RESOURCE),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let jwt = field(&v, "id_token")?;
    let kid = decode_header(jwt)?.kid.context("missing key ID")?;
    let keys: JwkSet = client
        .get("https://auth.openai.com/.well-known/jwks.json")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let key = DecodingKey::from_jwk(keys.find(&kid).context("unknown key ID")?)?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_required_spec_claims(&["iss", "aud", "exp", "sub"]);
    validation.set_issuer(&["https://auth.openai.com"]);
    validation.set_audience(&[&issued]);
    validation.leeway = 0;
    let claims = decode::<Value>(jwt, &key, &validation)?.claims;
    ensure!(field(&claims, "nonce")? == nonce, "nonce mismatch");
    let subject = field(&claims, "sub")?.to_owned();
    ensure!(
        prev.is_none_or(|a| a.subject == subject),
        "account mismatch"
    );
    Account {
        subject,
        client_id: issued,
        access: String::new(),
        refresh: String::new(),
        expires: 0,
    }
    .update(&dir, &v, true)?;
    ui.log("Connected to ChatGPT");
    Ok(())
}

fn catalog(v: &Value) -> Result<Vec<String>> {
    v["models"]
        .as_array()
        .context("missing model list")?
        .iter()
        .filter(|m| m["visibility"] == "list")
        .map(|m| {
            Ok(format!(
                "{}  {}",
                field(m, "slug")?,
                field(m, "display_name")?
            ))
        })
        .collect()
}
pub async fn models(client: &Client) -> Result<Vec<String>> {
    let v: Value = client
        .get("https://api.openai.com/v1/models")
        .bearer_auth(access(client).await?)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    catalog(&v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn binds_registration_and_state() {
        let parse = |q: &str, id: &str| {
            callback(
                &Url::parse(&format!("http://127.0.0.1/auth/callback?{q}")).unwrap(),
                "abc",
                id,
            )
        };
        assert!(parse("code=a&state=abc", DYNAMIC).is_err());
        assert!(parse("code=a&state=wrong&client_id=b", DYNAMIC).is_err());
        assert!(parse("code=a&state=abc&client_id=b", "old").is_err());
        assert!(parse("code=a&state=abc&state=abc", "old").is_err());
        assert_eq!(
            parse("code=a&state=abc&client_id=b", DYNAMIC).unwrap(),
            ("b".into(), "a".into())
        );
        assert_eq!(
            parse("code=c&state=abc", "old").unwrap(),
            ("old".into(), "c".into())
        );
    }
    #[test]
    fn account_requires_consent_and_rotates_private_credentials() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert_eq!(host(dir).unwrap(), host(dir).unwrap());
        let mut a = Account {
            access: String::new(),
            refresh: String::new(),
            subject: "user".into(),
            client_id: "client".into(),
            expires: 0,
        };
        let mut v =
            json!({"access_token":"a","refresh_token":"r","expires_in":3600,"scope":"openid"});
        assert!(a.update(dir, &v, true).is_err());
        let file = dir.join("auth.json");
        assert!(!file.exists());
        v["scope"] = json!(PLAN);
        a.update(dir, &v, true).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o077, 0);
        a.update(
            dir,
            &json!({"access_token":"b","refresh_token":"next","expires_in":3600}),
            false,
        )
        .unwrap();
        let stored: Account = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(stored.refresh, "next");
        assert_eq!(stored.access, "b");
    }
    #[tokio::test(flavor = "current_thread")]
    async fn concurrent_readers_do_not_require_a_refresh_lock() {
        let dir = tempfile::tempdir().unwrap();
        let _writer = locked(dir.path()).unwrap();
        let client = Client::new();
        let mut a = Account {
            access: "fresh".into(),
            refresh: String::new(),
            expires: now().unwrap() + 3600,
            client_id: "client".into(),
            subject: "user".into(),
        };
        save(dir.path(), "auth.json", &serde_json::to_vec(&a).unwrap()).unwrap();
        assert_eq!(access_in(&client, dir.path()).await.unwrap(), "fresh");
        a.expires = 0;
        save(dir.path(), "auth.json", &serde_json::to_vec(&a).unwrap()).unwrap();
        assert!(access_in(&client, dir.path()).await.is_err());
    }
    #[test]
    fn catalog_exposes_listed_models_in_server_order() {
        let list = json!({"models":[{"visibility":"list","slug":"b","display_name":"B"},{"visibility":"hide"},{"visibility":"list","slug":"a","display_name":"A"}]});
        assert_eq!(catalog(&list).unwrap(), ["b  B", "a  A"]);
    }
}
