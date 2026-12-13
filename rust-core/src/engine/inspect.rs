use super::*;
#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Finding {
    pub level: String,
    pub code: String,
    pub title: String,
    pub detail: String,
    pub fix: String,
}
#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Snapshot {
    pub fetch_errors: BTreeMap<String, String>,
    pub delegation: Vec<String>,
    pub dnspod_nameservers: Vec<String>,
    pub dnspod_enabled: bool,
    pub dnspod_status: String,
    pub dnspod_dns_status: String,
    pub dnspod_missing: bool,
    pub shadowed_records: Vec<String>,
    pub parent_leftovers: Vec<String>,
    pub fallback_origin: String,
    pub fallback_origin_status: String,
    pub custom_hostname: Custom,
    pub records: Vec<Record>,
}
#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Custom {
    pub exists: bool,
    pub status: String,
    pub ssl_status: String,
    pub validation_method: String,
    pub cert_expires_at: String,
    pub cert_authority: String,
    pub custom_origin: String,
    pub custom_origin_sni: String,
    pub custom_origin_record: OriginRecordState,
    pub ownership_txt: Txt,
    pub dcv_txt: Vec<Txt>,
    pub min_tls_version: String,
}
#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct OriginRecordState {
    pub checked: bool,
    pub found: bool,
    #[serde(rename = "type")]
    pub kind: String,
    pub content: String,
    pub proxied: bool,
}
#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Txt {
    pub name: String,
    pub value: String,
}
#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub line: String,
    pub value: String,
    pub ttl: u64,
    pub enabled: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Report {
    hostname_id: i64,
    hostname: String,
    pub snapshot: Snapshot,
    pub findings: Vec<Finding>,
    level: &'static str,
    summary: String,
    checked_at: String,
}
pub(super) fn finding(
    level: &str,
    code: &str,
    title: impl Into<String>,
    detail: impl Into<String>,
    fix: impl Into<String>,
) -> Finding {
    Finding {
        level: level.into(),
        code: code.into(),
        title: title.into(),
        detail: detail.into(),
        fix: fix.into(),
    }
}
pub(super) fn describe_cf(r: &cf::DnsRecord) -> String {
    format!("{} {} → {}", r.name, r.kind, r.content)
}
pub(super) fn leftovers(c: &cf::Client, z: &str, h: &Hostname) -> Result<Vec<cf::DnsRecord>> {
    Ok(c.records_by_comment(z, "splitdns")?
        .into_iter()
        .filter(|r| !(r.kind == "NS" && same(&r.name, &h.hostname)))
        .collect())
}
fn lookup(c: &cf::Client, z: &str, name: &str, origin: &str) -> OriginRecordState {
    let mut out = OriginRecordState::default();
    let n = normalize(name);
    let o = normalize(origin);
    if !n.is_empty() && (n == o || o.ends_with(&format!(".{n}"))) {
        if let Ok(records) = c.list_records(z, origin, "") {
            out.checked = true;
            if let Some(r) = records.first() {
                out.found = true;
                out.kind = r.kind.clone();
                out.content = r.content.clone();
                out.proxied = r.proxied
            }
        }
    }
    out
}
pub(super) fn inspect(app: &App, h: &Hostname) -> Report {
    let mut s = Snapshot::default();
    let mut fs = vec![];
    // Capture independent failures instead of treating a failed read as an empty zone.
    macro_rules! read {
        ($source:literal,$code:literal,$title:literal,$expr:expr) => {
            match $expr {
                Ok(x) => x,
                Err(e) => {
                    s.fetch_errors.insert($source.into(), e.to_string());
                    fs.push(finding(
                        "error",
                        concat!("fetch.", $code),
                        $title,
                        e.to_string(),
                        "检查凭据权限与域名归属, 修好后重新巡检",
                    ));
                    return;
                }
            }
        };
    }
    if delegated(h) {
        (|| {
            let c = read!(
                "parent",
                "parent_credential",
                "父区凭据不可用",
                cloudflare_client(app, h.cf_credential_id)
            );
            let z = read!(
                "parent",
                "parent_zone",
                "读取父区失败",
                c.zone_id_by_name(&h.parent_zone)
            );
            let ns = read!(
                "parent",
                "delegation",
                "读取委派记录失败",
                c.list_records(&z, &h.hostname, "NS")
            );
            s.delegation = ns.iter().map(|r| normalize(&r.content)).collect();
            match c.shadowed_records(&z, &h.hostname) {
                Ok(rs) => {
                    s.shadowed_records = rs
                        .iter()
                        .map(|r| format!("{} {}", r.name, r.kind))
                        .collect()
                }
                Err(e) => fs.push(finding(
                    "warn",
                    "fetch.shadowed",
                    "无法读取被遮蔽记录",
                    e.to_string(),
                    "确认 API Token 有该 zone 的 DNS 读取权限",
                )),
            }
            match leftovers(&c, &z, h) {
                Ok(rs) => s.parent_leftovers = rs.iter().map(describe_cf).collect(),
                Err(e) => {
                    s.fetch_errors.insert("leftovers".into(), e.to_string());
                    fs.push(finding(
                        "warn",
                        "fetch.leftovers",
                        "无法读取本工具在父区留下的记录",
                        e.to_string(),
                        "确认 API Token 有该 zone 的 DNS 读取权限",
                    ))
                }
            }
        })();
    }
    if !h.saas_zone.is_empty() {
        (|| {
            let c = read!(
                "saas",
                "saas_credential",
                "SaaS 区凭据不可用",
                cloudflare_client(app, saas_id(h))
            );
            let z = read!(
                "saas",
                "saas_zone",
                "读取 SaaS 区失败",
                c.zone_id_by_name(&h.saas_zone)
            );
            let fo = read!(
                "saas",
                "fallback_origin",
                "读取回退源失败",
                c.get_fallback_origin(&z)
            );
            s.fallback_origin = fo.origin;
            s.fallback_origin_status = fo.status;
            if let Some(ch) = read!(
                "saas",
                "custom_hostname",
                "读取自定义主机名失败",
                c.find_custom_hostname(&z, &h.hostname)
            ) {
                let ssl = ch.ssl;
                s.custom_hostname = Custom {
                    exists: true,
                    status: ch.status,
                    ssl_status: ssl.status,
                    validation_method: ssl.method,
                    cert_expires_at: ssl
                        .certificates
                        .first()
                        .map(|c| c.expires_on.clone())
                        .unwrap_or_default(),
                    cert_authority: ssl.certificate_authority,
                    custom_origin_record: lookup(&c, &z, &h.saas_zone, &ch.custom_origin_server),
                    custom_origin: ch.custom_origin_server,
                    custom_origin_sni: ch.custom_origin_sni,
                    ownership_txt: Txt {
                        name: ch.ownership_verification.name,
                        value: ch.ownership_verification.value,
                    },
                    dcv_txt: ssl
                        .validation_records
                        .into_iter()
                        .filter(|v| !v.txt_name.is_empty())
                        .map(|v| Txt {
                            name: v.txt_name,
                            value: v.txt_value,
                        })
                        .collect(),
                    min_tls_version: ssl.settings.min_tls_version,
                };
            }
        })();
    }
    (|| {
        let c = read!(
            "dnspod",
            "dnspod_credential",
            "DNSPod 凭据不可用",
            dnspod_client(app, h.dnspod_credential_id)
        );
        let z = zone(h);
        let d = c.describe_domain(z);
        if d.as_ref().is_err_and(dp::is_domain_not_found) {
            s.dnspod_missing = true;
            return;
        }
        let d = read!("dnspod", "dnspod_domain", "读取 DNSPod 域名失败", d);
        s.dnspod_nameservers = d.nameservers;
        s.dnspod_enabled = d.enabled;
        s.dnspod_status = d.status;
        s.dnspod_dns_status = d.dns_status;
        let rs = read!(
            "dnspod",
            "dnspod_records",
            "读取 DNSPod 解析记录失败",
            c.list_records(z)
        );
        s.records = rs.iter().map(Record::from).collect();
    })();
    fs.extend(evaluate(h, &s));
    let errors = fs.iter().filter(|x| x.level == "error").count();
    let warnings = fs.iter().filter(|x| x.level == "warn").count();
    let (level, summary) = if errors > 0 {
        ("error", format!("{errors} 项错误, {warnings} 项提醒"))
    } else if warnings > 0 {
        ("warn", format!("{warnings} 项提醒"))
    } else {
        ("ok", "配置完整".into())
    };
    Report {
        hostname_id: h.id,
        hostname: h.hostname.clone(),
        snapshot: s,
        findings: fs,
        level,
        summary,
        checked_at: now(app),
    }
}
impl From<&dp::Record> for Record {
    fn from(r: &dp::Record) -> Self {
        Self {
            name: r.name.clone(),
            kind: r.kind.clone(),
            line: r.line.clone(),
            value: r.value.clone(),
            ttl: r.ttl,
            enabled: r.enabled,
        }
    }
}
