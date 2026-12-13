use anyhow::{anyhow, bail, Result};
use reqwest::Method;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fmt, io::Read};

#[derive(Clone)]
pub struct Client {
    token: String,
    http: reqwest::blocking::Client,
    pub(super) base: String,
}

#[derive(Debug)]
struct ApiError(u16, String);
impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CF 返回错误 (HTTP {}): {}", self.0, self.1)
    }
}
impl std::error::Error for ApiError {}
pub fn is_not_found(err: &anyhow::Error) -> bool {
    matches!(err.downcast_ref::<ApiError>(), Some(ApiError(404, _)))
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Zone {
    pub id: String,
    pub name: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FallbackOrigin {
    pub origin: String,
    pub status: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DnsRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub content: String,
    pub proxied: bool,
    pub ttl: i64,
    pub priority: Option<i64>,
    pub comment: String,
}
#[derive(Debug, Default, Clone, Serialize)]
pub struct NewRecord {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub content: String,
    pub proxied: bool,
    pub ttl: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub comment: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomHostname {
    pub id: String,
    pub hostname: String,
    pub status: String,
    pub ssl: Ssl,
    pub ownership_verification: OwnershipVerification,
    pub custom_origin_server: String,
    pub custom_origin_sni: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnershipVerification {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub value: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Ssl {
    pub status: String,
    pub method: String,
    pub certificate_authority: String,
    pub validation_records: Vec<ValidationRecord>,
    pub validation_errors: Vec<ValidationError>,
    pub certificates: Vec<Certificate>,
    pub settings: Settings,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ValidationRecord {
    pub txt_name: String,
    pub txt_value: String,
    pub http_url: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ValidationError {
    pub message: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Certificate {
    pub expires_on: String,
    pub issuer: String,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub min_tls_version: String,
}

// encoding/json treats explicit null on a value field as its zero value.
// Cloudflare commonly sends null for comment and nested SSL fields.
fn omit_nulls(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.retain(|_, v| !v.is_null());
            for x in m.values_mut() {
                omit_nulls(x)
            }
        }
        Value::Array(xs) => xs.iter_mut().for_each(omit_nulls),
        _ => (),
    }
}
fn explain_sni(e: anyhow::Error) -> anyhow::Error {
    if e.to_string().contains("1456") {
        anyhow!("单独指定回源 SNI 是企业版 SSL for SaaS 才有的功能, 当前账号用不了。把这个回源的 SNI 留空或改成与源服务器同名即可 —— CF 默认就拿源服务器主机名当 SNI")
    } else {
        e
    }
}
fn origin_payload(origin: &str, sni: &str, create: bool) -> Value {
    let mut payload = json!({});
    if !create || !origin.is_empty() {
        payload["custom_origin_server"] = json!(origin);
    }
    if !sni.is_empty() && !sni.eq_ignore_ascii_case(origin) {
        payload["custom_origin_sni"] = json!(sni);
    }
    payload
}
impl Client {
    pub fn new(token: &str) -> Result<Self> {
        Ok(Self {
            token: token.to_owned(),
            http: super::http()?,
            base: "https://api.cloudflare.com/client/v4".into(),
        })
    }
    fn request(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        payload: Option<Value>,
    ) -> Result<Value> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .header("Accept", "application/json");
        if !query.is_empty() {
            req = req.query(query);
        }
        if let Some(body) = payload {
            req = req.json(&body);
        }
        let resp = req.send().map_err(|e| anyhow!("请求 CF 失败: {e}"))?;
        let status = resp.status().as_u16();
        let mut bytes = Vec::new();
        resp.take(8 << 20)
            .read_to_end(&mut bytes)
            .map_err(|e| anyhow!("读取 CF 响应失败: {e}"))?;
        let mut env: Value = serde_json::from_slice(&bytes)
            .map_err(|e| anyhow!("解析 CF 响应失败 (HTTP {status}): {e}"))?;
        if env["success"] != true || !(200..300).contains(&status) {
            let msgs: Vec<_> = env["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| {
                    format!(
                        "{} {}",
                        e["code"].as_i64().unwrap_or_default(),
                        e["message"].as_str().unwrap_or_default()
                    )
                })
                .collect();
            return Err(ApiError(
                status,
                if msgs.is_empty() {
                    "未提供错误详情".into()
                } else {
                    msgs.join("; ")
                },
            )
            .into());
        }
        Ok(env.get_mut("result").map(Value::take).unwrap_or_default())
    }
    fn decode<T: DeserializeOwned + Default>(mut v: Value) -> Result<T> {
        if v.is_null() {
            return Ok(T::default());
        }
        omit_nulls(&mut v);
        Ok(serde_json::from_value(v)?)
    }
    fn get<T: DeserializeOwned + Default>(&self, path: &str, q: &[(&str, &str)]) -> Result<T> {
        Self::decode(self.request(Method::GET, path, q, None)?)
    }
    fn delete(&self, path: &str) -> Result<()> {
        match self.request(Method::DELETE, path, &[], None) {
            Err(e) if !is_not_found(&e) => Err(e),
            _ => Ok(()),
        }
    }
    /// 翻到底再返回: 拆除与清理按这份列表判断"还有没有别人在用", 少读一页就会误删别人的线上记录。
    fn list<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        per_page: usize,
    ) -> Result<Vec<T>> {
        let mut all = vec![];
        for page in 1..=200 {
            let (size, number) = (per_page.to_string(), page.to_string());
            let mut q = query.to_vec();
            q.extend([("per_page", size.as_str()), ("page", number.as_str())]);
            let batch: Vec<T> = self.get(path, &q)?;
            let done = batch.len() < per_page;
            all.extend(batch);
            if done {
                return Ok(all);
            }
        }
        bail!("CF 返回的 {path} 超过 200 页, 无法确认已经读全")
    }
    pub fn verify_token(&self) -> Result<String> {
        Ok(self.get::<Value>("/user/tokens/verify", &[])?["status"]
            .as_str()
            .unwrap_or_default()
            .into())
    }
    pub fn list_zones(&self) -> Result<Vec<Zone>> {
        self.list("/zones", &[], 50)
    }
    pub fn list_zone_names(&self) -> Result<Vec<String>> {
        Ok(self.list_zones()?.into_iter().map(|z| z.name).collect())
    }
    pub fn zone_id_by_name(&self, name: &str) -> Result<String> {
        let zs: Vec<Zone> = self.get("/zones", &[("name", name)])?;
        if let Some(z) = zs.into_iter().find(|z| z.name == name) {
            return Ok(z.id);
        }
        bail!("在当前 token 可见范围内找不到 zone {name}")
    }
    pub fn list_records(&self, zone: &str, name: &str, kind: &str) -> Result<Vec<DnsRecord>> {
        let mut q = vec![];
        if !name.is_empty() {
            q.push(("name", name))
        }
        if !kind.is_empty() {
            q.push(("type", kind))
        }
        self.list(&format!("/zones/{zone}/dns_records"), &q, 100)
    }
    pub fn records_by_comment(&self, zone: &str, prefix: &str) -> Result<Vec<DnsRecord>> {
        let mut rs: Vec<DnsRecord> = self.list(
            &format!("/zones/{zone}/dns_records"),
            &[("comment.startswith", prefix)],
            100,
        )?;
        // Never delete unrelated records if the API ignores the filter.
        rs.retain(|r| r.comment.starts_with(prefix));
        Ok(rs)
    }
    pub fn shadowed_records(&self, zone: &str, name: &str) -> Result<Vec<DnsRecord>> {
        self.list(
            &format!("/zones/{zone}/dns_records"),
            &[
                ("include_shadow_metadata", "true"),
                ("shadowed_by_name", name),
            ],
            100,
        )
    }
    pub fn create_record(&self, zone: &str, mut record: NewRecord) -> Result<DnsRecord> {
        if record.ttl == 0 {
            record.ttl = 1;
        }
        Self::decode(self.request(
            Method::POST,
            &format!("/zones/{zone}/dns_records"),
            &[],
            Some(serde_json::to_value(record)?),
        )?)
    }
    pub fn delete_record(&self, zone: &str, id: &str) -> Result<()> {
        self.delete(&format!("/zones/{zone}/dns_records/{id}"))
    }
    pub fn delete_custom_hostname(&self, zone: &str, id: &str) -> Result<()> {
        self.delete(&format!("/zones/{zone}/custom_hostnames/{id}"))
    }
    pub fn delete_fallback_origin(&self, zone: &str) -> Result<()> {
        self.delete(&format!("/zones/{zone}/custom_hostnames/fallback_origin"))
    }
    pub fn get_fallback_origin(&self, zone: &str) -> Result<FallbackOrigin> {
        match self.get(
            &format!("/zones/{zone}/custom_hostnames/fallback_origin"),
            &[],
        ) {
            Err(e) if is_not_found(&e) => Ok(Default::default()),
            r => r,
        }
    }
    pub fn set_fallback_origin(&self, zone: &str, origin: &str) -> Result<FallbackOrigin> {
        Self::decode(self.request(
            Method::PUT,
            &format!("/zones/{zone}/custom_hostnames/fallback_origin"),
            &[],
            Some(json!({"origin":origin})),
        )?)
    }
    pub fn list_custom_hostnames(&self, zone: &str) -> Result<Vec<CustomHostname>> {
        self.list(&format!("/zones/{zone}/custom_hostnames"), &[], 50)
    }
    pub fn find_custom_hostname(
        &self,
        zone: &str,
        hostname: &str,
    ) -> Result<Option<CustomHostname>> {
        let list: Vec<CustomHostname> = self.get(
            &format!("/zones/{zone}/custom_hostnames"),
            &[("hostname", hostname), ("per_page", "50")],
        )?;
        Ok(list.into_iter().find(|x| x.hostname == hostname))
    }
    pub fn create_custom_hostname(
        &self,
        zone: &str,
        hostname: &str,
        origin: &str,
        sni: &str,
    ) -> Result<CustomHostname> {
        let mut body = origin_payload(origin, sni, true);
        body["hostname"] = json!(hostname);
        body["ssl"] = json!({"method":"txt","type":"dv","settings":{"min_tls_version":"1.2"}});
        Self::decode(
            self.request(
                Method::POST,
                &format!("/zones/{zone}/custom_hostnames"),
                &[],
                Some(body),
            )
            .map_err(explain_sni)?,
        )
    }
    pub fn update_custom_origin(
        &self,
        zone: &str,
        id: &str,
        origin: &str,
        sni: &str,
    ) -> Result<()> {
        self.request(
            Method::PATCH,
            &format!("/zones/{zone}/custom_hostnames/{id}"),
            &[],
            Some(origin_payload(origin, sni, false)),
        )
        .map_err(explain_sni)?;
        Ok(())
    }
}
