//! DNSPod API v20210323. Sign the exact serialized bytes sent on the wire.
//! TC3 signing: https://cloud.tencent.com/document/api/1427/56189
use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt;
const HOST: &str = "dnspod.tencentcloudapi.com";
const CONTENT_TYPE: &str = "application/json; charset=utf-8";
pub const DEFAULT_TTL: u64 = 600;
#[derive(Clone)]
pub struct Client {
    secret_id: String,
    secret_key: String,
    http: reqwest::blocking::Client,
    pub(super) base: String,
}
#[derive(Debug, Default, Clone, Serialize)]
pub struct Domain {
    pub nameservers: Vec<String>,
    pub grade: String,
    pub status: String,
    pub enabled: bool,
    pub dns_status: String,
}
#[derive(Debug, Default, Clone, Serialize)]
pub struct Record {
    pub id: u64,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub line: String,
    pub value: String,
    pub ttl: u64,
    pub enabled: bool,
}
#[derive(Debug, Default, Clone)]
pub struct NewRecord {
    pub sub_domain: String,
    pub kind: String,
    pub line: String,
    pub value: String,
    pub ttl: u64,
    pub priority: Option<u64>,
}
impl NewRecord {
    fn payload(&self, domain: &str) -> Value {
        let mut body = json!({"Domain":domain,"SubDomain":self.sub_domain,"RecordType":self.kind,"RecordLine":self.line,"Value":self.value,"TTL":if self.ttl==0{DEFAULT_TTL}else{self.ttl}});
        if let Some(mx) = self.priority {
            body["MX"] = json!(mx)
        }
        body
    }
}
#[derive(Debug, Default, Clone, Serialize)]
pub struct OwnershipTxt {
    pub domain: String,
    pub fqdn: String,
    pub value: String,
}

#[derive(Debug)]
enum Error {
    Api(String, String),
    Missing(String),
    Ownership(String),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(code, msg) => write!(f, "{code} {msg}"),
            Self::Missing(action) => write!(f, "{action}: DNSPod 上查不到这个域名"),
            Self::Ownership(msg) => write!(f, "需要先验证域名归属: {msg}"),
        }
    }
}
impl std::error::Error for Error {}
pub fn is_domain_not_found(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<Error>(), Some(Error::Missing(_)))
}
pub fn needs_ownership_txt(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<Error>(), Some(Error::Ownership(_)))
}
fn code(e: &anyhow::Error) -> &str {
    if let Some(Error::Api(s, _)) = e.downcast_ref::<Error>() {
        s
    } else {
        ""
    }
}
fn domain_error(action: &str, domain: &str, e: anyhow::Error) -> anyhow::Error {
    if ["NoDataOfDomain", "DomainNotExists", "DomainIsNotExist"]
        .iter()
        .any(|x| code(&e).contains(x))
    {
        Error::Missing(format!("{action} {domain}")).into()
    } else {
        anyhow!("{action} {domain} 失败: {e}")
    }
}

fn sign(key: &[u8], input: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(input.as_bytes());
    mac.finalize().into_bytes().to_vec()
}
fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}
impl Client {
    pub fn new(secret_id: &str, secret_key: &str) -> Result<Self> {
        Ok(Self {
            secret_id: secret_id.into(),
            secret_key: secret_key.into(),
            http: super::http().map_err(|e| anyhow!("创建 DNSPod 客户端失败: {e}"))?,
            base: format!("https://{HOST}/"),
        })
    }
    pub(super) fn authorization(&self, now: DateTime<Utc>, action: &str, body: &[u8]) -> String {
        let date = now.format("%Y-%m-%d").to_string();
        let headers = "content-type;host;x-tc-action";
        let canonical=format!("POST\n/\n\ncontent-type:{CONTENT_TYPE}\nhost:{HOST}\nx-tc-action:{}\n\n{headers}\n{:x}",action.to_ascii_lowercase(),Sha256::digest(body));
        let scope = format!("{date}/dnspod/tc3_request");
        let to_sign = format!(
            "TC3-HMAC-SHA256\n{}\n{scope}\n{:x}",
            now.timestamp(),
            Sha256::digest(canonical.as_bytes())
        );
        let date_key = sign(format!("TC3{}", self.secret_key).as_bytes(), &date);
        let service_key = sign(&date_key, "dnspod");
        let signature = hex::encode(sign(&sign(&service_key, "tc3_request"), &to_sign));
        format!(
            "TC3-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={headers}, Signature={signature}",
            self.secret_id
        )
    }
    fn call(&self, action: &str, payload: Value) -> Result<Value> {
        let body = serde_json::to_vec(&payload)?;
        let now = Utc::now();
        let response = self
            .http
            .post(&self.base)
            .header("Content-Type", CONTENT_TYPE)
            .header("X-TC-Action", action)
            .header("X-TC-Version", "2021-03-23")
            .header("X-TC-Timestamp", now.timestamp().to_string())
            .header("Authorization", self.authorization(now, action, &body))
            .body(body)
            .send()?;
        let status = response.status();
        let mut envelope: Value = response.json()?;
        let result = envelope
            .get_mut("Response")
            .map(Value::take)
            .unwrap_or_default();
        if !result["Error"].is_null() {
            let e = &result["Error"];
            return Err(Error::Api(string(&e["Code"]), string(&e["Message"])).into());
        }
        if !status.is_success() {
            bail!("DNSPod HTTP {status}")
        }
        if !result.is_object() {
            bail!("DNSPod 返回空结果")
        }
        Ok(result)
    }
    pub fn describe_domain(&self, domain: &str) -> Result<Domain> {
        let resp = self
            .call("DescribeDomain", json!({"Domain":domain}))
            .map_err(|e| domain_error("查询域名", domain, e))?;
        let info = &resp["DomainInfo"];
        if info.is_null() {
            bail!("查询域名 {domain} 返回空结果")
        }
        let status = string(&info["Status"]);
        Ok(Domain {
            nameservers: info["DnspodNsList"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            grade: string(&info["Grade"]),
            enabled: !matches!(status.to_ascii_uppercase().as_str(), "PAUSE" | "SPAM"),
            status,
            dns_status: string(&info["DnsStatus"]),
        })
    }
    pub fn count_domains(&self) -> Result<u64> {
        Ok(
            self.call("DescribeDomainList", json!({"Limit":1}))?["DomainCountInfo"]["AllTotal"]
                .as_u64()
                .unwrap_or_default(),
        )
    }
    pub fn list_domain_names(&self) -> Result<Vec<String>> {
        Ok(
            self.call("DescribeDomainList", json!({"Limit":3000}))?["DomainList"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d["Name"].as_str().map(str::to_owned))
                .collect(),
        )
    }
    pub fn list_records(&self, domain: &str) -> Result<Vec<Record>> {
        let mut records = vec![];
        for offset in (0u64..).step_by(100) {
            let resp = match self.call(
                "DescribeRecordList",
                json!({"Domain":domain,"Offset":offset,"Limit":100}),
            ) {
                Err(e) if code(&e) == "ResourceNotFound.NoDataOfRecord" => break,
                Err(e) => return Err(domain_error("查询解析记录", domain, e)),
                Ok(v) => v,
            };
            let Some(batch) = resp["RecordList"].as_array() else {
                break;
            };
            for r in batch.iter().filter(|v| !v.is_null()) {
                records.push(Record {
                    id: r["RecordId"].as_u64().unwrap_or_default(),
                    name: string(&r["Name"]),
                    kind: string(&r["Type"]),
                    line: string(&r["Line"]),
                    value: string(&r["Value"]),
                    ttl: r["TTL"].as_u64().unwrap_or_default(),
                    enabled: r["Status"] == "ENABLE",
                });
            }
            if batch.is_empty()
                || records.len() as u64
                    >= resp["RecordCountInfo"]["TotalCount"]
                        .as_u64()
                        .unwrap_or_default()
            {
                break;
            }
        }
        Ok(records)
    }
    pub fn create_domain(&self, domain: &str) -> Result<()> {
        if let Err(e) = self.call("CreateDomain", json!({"Domain":domain})) {
            if let Some(Error::Api(code, msg)) = e.downcast_ref::<Error>() {
                if code.contains("DomainExists") || code.contains("DomainIsAliasDomain") {
                    return Ok(());
                }
                if code.contains("Quhui") || code.contains("Verif") {
                    return Err(Error::Ownership(msg.clone()).into());
                }
            }
            bail!("添加域名 {domain} 失败: {e}")
        }
        Ok(())
    }
    pub fn enable_domain(&self, domain: &str) -> Result<()> {
        self.call(
            "ModifyDomainStatus",
            json!({"Domain":domain,"Status":"enable"}),
        )
        .map_err(|e| anyhow!("启用 {domain} 的解析失败: {e}"))?;
        Ok(())
    }
    pub fn delete_domain(&self, domain: &str) -> Result<()> {
        if let Err(e) = self.call("DeleteDomain", json!({"Domain":domain})) {
            let err = domain_error("删除域名", domain, e);
            if !is_domain_not_found(&err) {
                return Err(err);
            }
        }
        Ok(())
    }
    pub fn delete_record(&self, domain: &str, id: u64) -> Result<()> {
        if let Err(e) = self.call("DeleteRecord", json!({"Domain":domain,"RecordId":id})) {
            if !code(&e).contains("RecordIdInvalid") && !code(&e).contains("NoDataOfRecord") {
                bail!("删除 {domain} 的记录 {id} 失败: {e}")
            }
        }
        Ok(())
    }
    pub fn subdomain_ownership_txt(&self, zone: &str) -> Result<OwnershipTxt> {
        let r = self
            .call(
                "CreateSubdomainValidateTXTValue",
                json!({"DomainZone":zone}),
            )
            .map_err(|e| anyhow!("获取 {zone} 的归属验证 TXT 失败: {e}"))?;
        let mut sub = string(&r["SubDomain"]);
        if sub.is_empty() {
            sub = string(&r["Subdomain"])
        }
        let domain = string(&r["Domain"]);
        let value = string(&r["Value"]);
        if domain.is_empty() || sub.is_empty() || value.is_empty() {
            bail!("DNSPod 没给出完整的验证记录 (域名 {domain:?} 主机记录 {sub:?})")
        }
        Ok(OwnershipTxt {
            fqdn: format!("{sub}.{domain}"),
            domain,
            value,
        })
    }
    pub fn modify_record(&self, domain: &str, id: u64, record: NewRecord) -> Result<()> {
        let mut payload = record.payload(domain);
        payload["RecordId"] = json!(id);
        self.call("ModifyRecord", payload)
            .map_err(|e| anyhow!("修改 {domain} 的记录 {id} 失败: {e}"))?;
        Ok(())
    }
    pub fn create_record(&self, domain: &str, record: NewRecord) -> Result<()> {
        if let Err(e) = self.call("CreateRecord", record.payload(domain)) {
            if code(&e) != "InvalidParameter.RecordExists" {
                bail!(
                    "添加记录 {}.{domain} ({}) 失败: {e}",
                    record.sub_domain,
                    record.line
                )
            }
        }
        Ok(())
    }
}
