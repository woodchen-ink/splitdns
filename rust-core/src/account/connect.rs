//! CZL Connect public client: code + PKCE S256 only. No client secret.
use crate::config::Config;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use reqwest::{Client, RequestBuilder};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fmt, time::Duration};
use url::Url;

pub(super) fn random<const N: usize>() -> Result<String, String> {
    let mut bytes = [0; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|e| format!("生成随机数失败: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(super) fn authorize(cfg: &Config, state: &str, verifier: &str) -> Url {
    let mut url = Url::parse("https://connect.czl.net/oauth2/authorize").unwrap();
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &cfg.client_id)
        .append_pair("redirect_uri", &cfg.redirect_uri)
        .append_pair("state", state)
        .append_pair(
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)),
        )
        .append_pair("code_challenge_method", "S256");
    if !cfg.scope.is_empty() {
        url.query_pairs_mut().append_pair("scope", &cfg.scope);
    }
    url
}

// encoding/json accepted null and missing scalars in legacy CZL responses.
fn nullable<'de, T: Deserialize<'de> + Default, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(input)?.unwrap_or_default())
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Token {
    #[serde(deserialize_with = "nullable")]
    pub access_token: String,
    #[serde(deserialize_with = "nullable")]
    pub refresh_token: String,
    #[serde(deserialize_with = "nullable")]
    pub expires_in: i64,
    #[serde(deserialize_with = "nullable")]
    pub scope: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Profile {
    #[serde(deserialize_with = "nullable")]
    pub id: i64,
    #[serde(deserialize_with = "nullable")]
    pub username: String,
    #[serde(deserialize_with = "nullable")]
    pub nickname: String,
    #[serde(deserialize_with = "nullable")]
    pub email: String,
    #[serde(deserialize_with = "nullable")]
    pub avatar: String,
}

#[derive(Debug)]
pub(super) struct Failure {
    status: u16,
    code: String,
    message: String,
}

impl Failure {
    fn local(message: impl Into<String>) -> Self {
        Self {
            status: 0,
            code: String::new(),
            message: message.into(),
        }
    }

    fn remote(status: u16, body: &[u8]) -> Self {
        let data: Value = serde_json::from_slice(body).unwrap_or_default();
        let code = data["error"].as_str().unwrap_or_default();
        let description = ["error_description", "message", "msg"]
            .iter()
            .filter_map(|k| data[*k].as_str())
            .find(|v| !v.is_empty())
            .unwrap_or_default();
        let mut detail = [code, description]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(": ");
        if detail.is_empty() {
            let raw = String::from_utf8_lossy(body)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            detail = raw.chars().take(200).collect();
            if detail.len() < raw.len() {
                detail.push('…');
            }
            if detail.is_empty() {
                detail.push_str("未提供错误详情");
            }
        }
        Self {
            status,
            code: code.to_owned(),
            message: format!("CZL Connect 返回错误 (HTTP {status}): {detail}"),
        }
    }

    pub fn invalid_grant(&self) -> bool {
        self.code == "invalid_grant"
    }
    pub fn unauthorized(&self) -> bool {
        self.status == 401 || self.code == "invalid_token"
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

async fn send<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, Failure> {
    let mut response = request
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| Failure::local(format!("请求 CZL Connect 失败: {e}")))?;
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| Failure::local(format!("读取 CZL Connect 响应失败: {e}")))?
    {
        if body.len() + chunk.len() > 1 << 20 {
            return Err(Failure::local("CZL Connect 响应过大"));
        }
        body.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        return Err(Failure::remote(status.as_u16(), &body));
    }
    serde_json::from_slice(&body).map_err(|e| {
        Failure::local(format!(
            "解析 CZL Connect 响应失败 (HTTP {}): {e}",
            status.as_u16()
        ))
    })
}

pub(super) struct Connect {
    http: Client,
    #[cfg(test)]
    pub base: String,
}

impl Default for Connect {
    fn default() -> Self {
        Self {
            http: Client::builder()
                .timeout(Duration::from_secs(20))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("CZL HTTP client"),
            #[cfg(test)]
            base: "http://127.0.0.1:0".to_owned(),
        }
    }
}

impl Connect {
    fn endpoint(&self, path: &str) -> String {
        #[cfg(not(test))]
        let base = "https://connect.czl.net";
        #[cfg(test)]
        let base = &self.base;
        format!("{base}/api/oauth2/{path}")
    }

    async fn token(&self, form: &[(&str, &str)]) -> Result<Token, Failure> {
        let tok: Token = send(self.http.post(self.endpoint("token")).form(form)).await?;
        if tok.access_token.is_empty() {
            return Err(Failure::local("授权服务器没有返回 access_token"));
        }
        Ok(tok)
    }

    pub async fn exchange(
        &self,
        cfg: &Config,
        code: &str,
        verifier: &str,
    ) -> Result<Token, Failure> {
        self.token(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &cfg.client_id),
            ("redirect_uri", &cfg.redirect_uri),
            ("code_verifier", verifier),
        ])
        .await
    }

    pub async fn refresh(&self, cfg: &Config, refresh: &str) -> Result<Token, Failure> {
        self.token(&[
            ("grant_type", "refresh_token"),
            ("client_id", &cfg.client_id),
            ("refresh_token", refresh),
        ])
        .await
    }

    pub async fn profile(&self, token: &str) -> Result<Profile, Failure> {
        send(self.http.get(self.endpoint("userinfo")).bearer_auth(token)).await
    }
}
